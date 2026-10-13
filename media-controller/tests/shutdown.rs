#![cfg(target_os = "linux")]

use std::{
    fs,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct WatchProcess {
    child: Child,
    output: std::path::PathBuf,
}
impl Drop for WatchProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.output);
    }
}

// A service stop must not hang while Tokio's uncancellable stdin worker waits on an open pipe.
// This also verifies that missing connection settings still leave the watch UI running.
#[test]
fn sigterm_exits_with_stdin_open() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::temp_dir().join(format!("tf790-shutdown-{}.ppm", std::process::id()));
    let mut command = Command::new(env!("CARGO_BIN_EXE_tf790-media-controller"));
    command
        .args(["--watch"])
        .arg(&output)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in [
        "TF790_HOST",
        "TF790_USB_HOST",
        "TF790_WIFI_HOST",
        "MEDIA_HOST",
        "TF790_TOKEN",
        "MEDIA_TOKEN",
        "TF790_QUIC_CERT_SHA256",
        "MEDIA_CERT_SHA256",
        "TF790_POSITION_INTERVAL_MS",
    ] {
        command.env_remove(name);
    }
    let mut process = WatchProcess {
        child: command.spawn()?,
        output,
    };
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    while !process.output.exists() {
        assert!(
            process.child.try_wait()?.is_none(),
            "offline watch exited before rendering"
        );
        assert!(
            Instant::now() < ready_deadline,
            "offline watch failed to render"
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Allow the first render to finish and the runtime to enter its stdin read.
    thread::sleep(Duration::from_millis(500));
    // SAFETY: child.id() is the live subprocess owned by this test; kill uses no pointers.
    assert_eq!(
        unsafe { libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = process.child.try_wait()? {
            assert!(
                status.success(),
                "watch failed during SIGTERM shutdown: {status}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "SIGTERM hung with stdin open");
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
