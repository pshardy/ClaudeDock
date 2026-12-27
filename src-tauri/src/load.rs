// How busy this PC is: its processor, memory and graphics cards. The panel shows
// it in the details of a PC, here or on another PC.
//
// It is read only when somebody asks, which a panel does every few seconds while
// the details are open. Nothing runs in between.
//
// Windows' performance counters give the load and the used memory of a card of
// any maker, the same numbers as in Task Manager. They name a card only by its
// LUID, a number that Windows gives it until the next restart. DXGI knows the
// name and the size of the memory for a LUID.

use serde::{Deserialize, Serialize};

/// What the panel shows. A value that can't be read is left out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Load {
    /// In percent, over all cores.
    #[serde(default)]
    pub cpu: Option<f64>,
    #[serde(default)]
    pub memory: Option<Memory>,
    #[serde(default)]
    pub cards: Vec<Card>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    pub used_mb: u64,
    pub total_mb: u64,
}

/// One graphics card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub name: String,
    /// The load of its busiest engine, in percent.
    #[serde(default)]
    pub load: Option<f64>,
    /// Its own memory.
    #[serde(default)]
    pub memory: Option<Memory>,
}

/// Reads the load now. It takes about half a second, because a load is measured
/// between two moments. Call it from a thread that may block. Callers at the
/// same time share one reading.
pub fn read() -> Load {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(Instant, Load)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, load)) = &*last {
        if at.elapsed() < Duration::from_secs(1) {
            return load.clone();
        }
    }
    let load = imp::measure();
    *last = Some((Instant::now(), load.clone()));
    load
}

/// The part of a counter's instance name that says which card it is about, as in
/// `pid_4_luid_0x00000000_0x0000D1A2_phys_0_eng_3_engtype_3D`.
fn luid_of(instance: &str) -> Option<(u32, u32)> {
    let hex = |s: &str| u32::from_str_radix(s.strip_prefix("0x")?, 16).ok();
    let mut parts = instance.split('_').skip_while(|p| *p != "luid").skip(1);
    Some((hex(parts.next()?)?, hex(parts.next()?)?))
}

/// The load of one card. Each program has its own number for each engine of the
/// card. They add up for an engine, and the busiest engine counts.
fn busiest_engine(values: &[(String, f64)], luid: (u32, u32)) -> Option<f64> {
    let mut engines = std::collections::HashMap::new();
    for (instance, value) in values.iter().filter(|(i, _)| luid_of(i) == Some(luid)) {
        let engine = instance.split_once("_phys_").map_or(instance.as_str(), |(_, e)| e);
        *engines.entry(engine).or_insert(0.0) += value;
    }
    engines.into_values().reduce(f64::max).map(|v: f64| v.clamp(0.0, 100.0))
}

#[cfg(not(windows))]
mod imp {
    pub fn measure() -> super::Load {
        super::Load::default()
    }
}

#[cfg(windows)]
mod imp {
    use super::{busiest_engine, luid_of, Card, Load, Memory};
    use std::time::Duration;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetSystemTimes;

    /// The values of a counter by instance name.
    type Values = Vec<(String, f64)>;

    const MB: u64 = 1024 * 1024;

    /// Keeps a value above 100. The `windows` crate lacks this constant.
    const PDH_FMT_NOCAP100: u32 = 0x8000;

    pub fn measure() -> Load {
        let counters = Counters::open();
        let before = cpu_times();
        std::thread::sleep(Duration::from_millis(500));
        let after = cpu_times();
        let (engines, used) = counters.map(|c| c.read()).unwrap_or_default();
        let cpu = before.zip(after).and_then(|((idle0, all0), (idle1, all1))| {
            let all = all1.checked_sub(all0).filter(|a| *a > 0)?;
            Some((1.0 - idle1.saturating_sub(idle0) as f64 / all as f64).clamp(0.0, 1.0) * 100.0)
        });
        let cards = cards()
            .into_iter()
            .map(|(luid, name, total)| {
                // A card can have several memory segments, each with a value.
                let used: f64 = used.iter().filter(|(i, _)| luid_of(i) == Some(luid)).map(|(_, v)| *v).sum();
                Card {
                    name,
                    load: busiest_engine(&engines, luid),
                    memory: (total > 0).then_some(Memory { used_mb: used as u64 / MB, total_mb: total / MB }),
                }
            })
            .collect();
        Load { cpu, memory: memory(), cards }
    }

    /// The idle time and the total time of all cores since the start.
    fn cpu_times() -> Option<(u64, u64)> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: the pointers refer to live local values.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        let n = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        // The kernel time includes the idle time.
        Some((n(idle), n(kernel) + n(user)))
    }

    fn memory() -> Option<Memory> {
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: `dwLength` holds the size of the structure, as required.
        unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
        Some(Memory { used_mb: m.ullTotalPhys.saturating_sub(m.ullAvailPhys) / MB, total_mb: m.ullTotalPhys / MB })
    }

    /// The LUID, the name and the memory in bytes of each real card.
    fn cards() -> Vec<((u32, u32), String, u64)> {
        let mut out = Vec::new();
        // SAFETY: plain COM calls on objects that this function owns.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return out;
            };
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let Ok(d) = adapter.GetDesc1() else { continue };
                if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let end = d.Description.iter().position(|c| *c == 0).unwrap_or(d.Description.len());
                let luid = (d.AdapterLuid.HighPart as u32, d.AdapterLuid.LowPart);
                out.push((luid, String::from_utf16_lossy(&d.Description[..end]).trim().to_string(), d.DedicatedVideoMemory as u64));
            }
        }
        out
    }

    /// An open query for the counters of all cards, with its first sample taken.
    struct Counters {
        query: PDH_HQUERY,
        engines: PDH_HCOUNTER,
        used: PDH_HCOUNTER,
    }

    impl Counters {
        fn open() -> Option<Counters> {
            let mut c = Counters { query: Default::default(), engines: Default::default(), used: Default::default() };
            // SAFETY: the handles are live local values, and `Drop` closes the
            // query with its counters.
            unsafe {
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut c.query) != 0 {
                    // Nothing to close.
                    std::mem::forget(c);
                    return None;
                }
                let ok = PdhAddEnglishCounterW(c.query, w!(r"\GPU Engine(*)\Utilization Percentage"), 0, &mut c.engines) == 0
                    && PdhAddEnglishCounterW(c.query, w!(r"\GPU Adapter Memory(*)\Dedicated Usage"), 0, &mut c.used) == 0
                    && PdhCollectQueryData(c.query) == 0;
                ok.then_some(c)
            }
        }

        /// Takes the second sample. Returns the load of each engine for each
        /// program, and the used memory in bytes, both by instance name.
        fn read(&self) -> (Values, Values) {
            // SAFETY: the query is open.
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return Default::default();
            }
            (values(self.engines), values(self.used))
        }
    }

    impl Drop for Counters {
        fn drop(&mut self) {
            // SAFETY: the query is open, and nothing uses it after this.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    fn values(counter: PDH_HCOUNTER) -> Values {
        let format = PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100);
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: the first call only asks for the size. The second one gets a
        // buffer of at least that size, aligned for the items. The names point
        // into the buffer, which is alive while they are read.
        unsafe {
            if PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, None) != PDH_MORE_DATA {
                return Vec::new();
            }
            let item = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            let mut buf = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); (size as usize).div_ceil(item)];
            if PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, Some(buf.as_mut_ptr())) != 0 {
                return Vec::new();
            }
            buf.iter()
                .take(count as usize)
                // 0 and 1 mean valid data, old or new.
                .filter(|i| i.FmtValue.CStatus <= 1)
                .filter_map(|i| Some((i.szName.to_string().ok()?, i.FmtValue.Anonymous.doubleValue)))
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cards_load_is_that_of_its_busiest_engine() {
        let v = |pid: u32, luid: &str, eng: u32, x: f64| (format!("pid_{pid}_luid_0x00000000_{luid}_phys_0_eng_{eng}_engtype_3D"), x);
        let values = [v(1, "0x0000D1A2", 0, 30.0), v(2, "0x0000D1A2", 0, 25.0), v(1, "0x0000D1A2", 1, 40.0), v(1, "0x0000BEEF", 0, 99.0)];
        assert_eq!(busiest_engine(&values, (0, 0xD1A2)), Some(55.0));
        assert_eq!(busiest_engine(&values, (0, 1)), None);
        assert_eq!(luid_of("luid_0x00000001_0x0000000A_phys_0"), Some((1, 10)));
        assert_eq!(luid_of("_Total"), None);
    }

    #[test]
    #[cfg(windows)]
    fn this_pcs_memory_can_be_read() {
        let load = read();
        let m = load.memory.unwrap();
        assert!(m.used_mb > 0 && m.used_mb <= m.total_mb);
        assert!(load.cpu.is_some_and(|c| (0.0..=100.0).contains(&c)));
        println!("{load:?}");
    }
}
