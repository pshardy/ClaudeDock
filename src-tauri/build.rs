fn main() {
    pty_host_build_id();
    // tray.rs embeds the tray lenses with `include_image!`, which reads a copy
    // cached in OUT_DIR, so Cargo doesn't see a change to the PNGs themselves.
    // Rerunning this script on any change in the folder recompiles the crate.
    println!("cargo:rerun-if-changed=icons/tray");
    tauri_build::build()
}

/// Sets `CLAUDEDOCK_PTY_HOST_BUILD_ID` for every target in the crate: a hash of
/// the files compiled into `claude-dock-pty-host.exe`, plus Cargo.toml,
/// Cargo.lock and the build profile. The UI and the host both read it through
/// `ptyhost::proto::BUILD_ID`. Any change to the host gives a new id, so a new
/// build starts a new host for new terminals, and the running host keeps its
/// own terminals until they close. A build that leaves the host unchanged gets
/// the same id and reuses the running host.
///
/// Carriage returns are skipped, so a checkout with Windows line endings
/// hashes the same as one with Unix line endings.
///
/// The environment variable `CLAUDEDOCK_PTY_HOST_BUILD_SALT`, when set, is
/// hashed too. It gives a build a new host build id without a code change, to
/// test how a new UI drives an older host while that host drains.
fn pty_host_build_id() {
    // Cargo.toml is included because dependency features and the release
    // profile change the compiled host as much as its source does.
    const INPUTS: [&str; 7] = [
        "src/bin/claude-dock-pty-host.rs",
        "src/ptyhost/proto.rs",
        "src/ptyhost/ring.rs",
        "src/ptyhost/dsr.rs",
        "src/ptyhost/server.rs",
        "Cargo.lock",
        "Cargo.toml",
    ];
    // FNV-1a, 64-bit. It only has to tell builds apart, not resist attack.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            if b == b'\r' {
                continue;
            }
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for path in INPUTS {
        println!("cargo:rerun-if-changed={path}");
        feed(path.as_bytes());
        feed(&std::fs::read(path).unwrap_or_default());
    }
    feed(std::env::var("PROFILE").unwrap_or_default().as_bytes());
    println!("cargo:rerun-if-env-changed=CLAUDEDOCK_PTY_HOST_BUILD_SALT");
    feed(std::env::var("CLAUDEDOCK_PTY_HOST_BUILD_SALT").unwrap_or_default().as_bytes());
    println!("cargo:rustc-env=CLAUDEDOCK_PTY_HOST_BUILD_ID={hash:016x}");
}
