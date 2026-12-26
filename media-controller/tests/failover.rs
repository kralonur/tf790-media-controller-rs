#![cfg(target_os = "linux")]

use std::{
    net::UdpSocket,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Panel {
    child: Child,
    output: std::path::PathBuf,
}
impl Drop for Panel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.output);
    }
}

// With the cable unplugged the panel must find the host over Wi-Fi by itself, and come back to USB
// when Wi-Fi does not answer either. Both hosts here are silent, so only the attempts are visible.
#[test]
fn silent_link_gives_way_to_the_other_one() -> Result<(), Box<dyn std::error::Error>> {
    // A failed attempt takes up to five seconds, plus the delay once both links have failed.
    let deadline = Some(Duration::from_secs(12));
    let (usb, wifi) = (
        UdpSocket::bind("127.0.0.1:0")?,
        UdpSocket::bind("127.0.0.1:0")?,
    );
    usb.set_read_timeout(deadline)?;
    wifi.set_read_timeout(deadline)?;
    let output = std::env::temp_dir().join(format!("tf790-failover-{}.ppm", std::process::id()));
    let _panel = Panel {
        child: Command::new(env!("CARGO_BIN_EXE_tf790-media-controller"))
            .arg("--watch")
            .arg(&output)
            .env("TF790_USB_HOST", format!("quic://{}", usb.local_addr()?))
            .env("TF790_WIFI_HOST", format!("quic://{}", wifi.local_addr()?))
            .env("TF790_TRANSPORT", "usb")
            .env("TF790_TOKEN", "token")
            .env("TF790_QUIC_CERT_SHA256", "00".repeat(32))
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
        output,
    };
    let mut packet = [0; 2048];
    usb.recv(&mut packet)?;
    let started = Instant::now();
    wifi.set_nonblocking(true)?;
    assert!(
        wifi.recv(&mut packet).is_err(),
        "the chosen link was not tried first"
    );
    wifi.set_nonblocking(false)?;
    wifi.recv(&mut packet)?;
    // This is how long every start on a charger takes.
    let waited = started.elapsed();
    assert!(waited < Duration::from_secs(4), "{waited:?}");
    // Forget the retransmissions of the first attempt; what follows is a new one.
    usb.set_nonblocking(true)?;
    while usb.recv(&mut packet).is_ok() {}
    usb.set_nonblocking(false)?;
    usb.recv(&mut packet)?;
    Ok(())
}
