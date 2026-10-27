// Is this PC hosting a Steam Remote Play stream right now?
//
// Used to suppress notifications while streaming: a toast on the host desktop is
// captured into the stream and shows up on the TV. Steam has no public "stream
// active" flag and runs no streaming-only process on the host, but it does swap
// the Windows default playback device for the length of every session. Its
// `logs/streaming_log.txt` shows the pattern: it captures game audio from
// "Speakers (Steam Streaming Speakers)", and logs "Restoring default audio
// device: ..." when the session ends. So the default render endpoint's name is
// a live signal that needs no polling and cannot go stale.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

/// Substring of the friendly name Steam gives its virtual audio endpoints, for
/// example "Speakers (Steam Streaming Speakers)". Compared case-insensitively.
const STEAM_STREAMING_DEVICE: &str = "steam streaming";

/// True iff the default playback device is one of Steam's streaming endpoints,
/// which Steam makes the default only while a Remote Play session is active.
/// Any failure to query the device returns false, so a broken query never
/// silences notifications.
pub fn is_steam_streaming() -> bool {
    default_render_device_name()
        .map(|name| name.to_lowercase().contains(STEAM_STREAMING_DEVICE))
        .unwrap_or(false)
}

/// Friendly name of the default render endpoint for the console role, the role
/// games and most apps play to.
fn default_render_device_name() -> Option<String> {
    unsafe {
        // The caller is the watcher actor's thread, which may or may not have
        // COM initialized. S_FALSE (already initialized) still requires the
        // balancing CoUninitialize; RPC_E_CHANGED_MODE (already an STA) does
        // not, and COM is still usable in that case.
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let name = query_default_render_device_name();
        if com.is_ok() {
            CoUninitialize();
        }
        name
    }
}

unsafe fn query_default_render_device_name() -> Option<String> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
    let props = device.OpenPropertyStore(STGM_READ).ok()?;
    let mut value = props.GetValue(&PKEY_Device_FriendlyName).ok()?;
    let name = PropVariantToStringAlloc(&value).ok().map(|pwstr| {
        let s = pwstr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s
    });
    let _ = PropVariantClear(&mut value);
    name
}
