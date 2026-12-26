use super::*;
use media_protocol::firmware::{IMAGE_SIZE, MAGIC, hex, sha256};

fn image(version: u8) -> Vec<u8> {
    let mut bytes = vec![0xff; IMAGE_SIZE];
    bytes[..4].copy_from_slice(b"hsqs");
    bytes[12..16].copy_from_slice(&262144u32.to_le_bytes());
    bytes[20..24].copy_from_slice(&[4, 0, 18, 0]);
    bytes[28..32].copy_from_slice(&[4, 0, 0, 0]);
    bytes[40..48].copy_from_slice(&4096u64.to_le_bytes());
    bytes[1024] = version;
    let target = IMAGE_SIZE - 128;
    let checksum = IMAGE_SIZE - 64;
    bytes[target - MAGIC.len()..target].copy_from_slice(MAGIC);
    bytes[target..checksum].fill(b'0');
    let sum = hex(&sha256(&bytes[..checksum]));
    bytes[checksum..].copy_from_slice(sum.as_bytes());
    bytes
}

fn firmware_host(case: &str) -> Result<(Processes, SocketAddr)> {
    let directory = std::env::temp_dir().join(format!("tf790-{case}-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let (dbus, bus) = start_bus()?;
    let mut processes = Processes {
        children: vec![dbus],
        directory: directory.clone(),
    };
    let path = directory.join("next.img");
    fs::write(&path, image(2))?;
    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    processes.children.push(start_host_command(
        Command::new(env!("CARGO_BIN_EXE_media-host"))
            .arg("--update")
            .arg(path),
        &directory,
        &bus,
        address,
        &[],
    )?);
    Ok((processes, address))
}

#[tokio::test]
async fn firmware_only_once_after_authentication_and_verified_backup() -> Result<()> {
    for approve in [false, true] {
        let (host, address) = firmware_host(if approve { "approve" } else { "decline" })?;
        let config = client_config(&host.directory, address)?;
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
        endpoint.set_default_client_config(raw_client_config(&host.directory)?);
        let mut auth = AuthRequest::new("wrong-token", 372, 372);
        auth.ota = true;
        let connection = endpoint.connect(address, "tf790-media-host")?.await?;
        let (mut control, replies) = connection.open_bi().await?;
        write_json(&mut control, &auth).await?;
        let response = timeout(DEADLINE, JsonReader::new(replies).receive()).await??;
        assert!(
            matches!(response, Some(ServerMessage::Error { message }) if message.contains("unauthorized"))
        );

        // A regular, authenticated media client must also leave the offer available.
        let mut client = MediaClient::connect(config.clone())
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        receive_state(&mut client).await?;
        drop(client);

        let mut session = MediaSession::updatable(config.clone(), || Ok(image(1)));
        let update = timeout(LINK_LOSS_DEADLINE, async {
            loop {
                match session.receive().await.context("session stopped")? {
                    SessionEvent::Firmware(update) => {
                        return update.map_err(|e| anyhow::anyhow!(e.to_string()));
                    }
                    SessionEvent::Error(e) => anyhow::bail!("{e}"),
                    SessionEvent::Disconnected(reason) => anyhow::bail!("disconnected: {reason:?}"),
                    _ => {}
                }
            }
        })
        .await??;
        let backups =
            fs::read_dir(host.directory.join("backups"))?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(backups.len(), 1);
        assert!(fs::read(backups[0].path())? == image(1));
        assert_eq!(update.prefix(), hex(&sha256(&image(2))[..8]));
        let staged = update
            .decide(approve)
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        if approve {
            let (current, next) = staged.context("missing approved images")?;
            assert!(current == image(1));
            assert!(next == image(2));
        } else {
            assert!(staged.is_none());
        }
        drop(session);

        // Check for the start of a second offer, not a timeout on another full transfer.
        auth.token = config.token;
        let connection = endpoint.connect(address, "tf790-media-host")?.await?;
        let (mut control, replies) = connection.open_bi().await?;
        write_json(&mut control, &auth).await?;
        let response = timeout(DEADLINE, JsonReader::new(replies).receive()).await??;
        assert!(matches!(response, Some(ServerMessage::State(_))));
        assert!(
            timeout(Duration::from_secs(1), connection.accept_bi())
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn firmware_backup_failure_prevents_prompt() -> Result<()> {
    let (host, address) = firmware_host("backup-failure")?;
    // A file in place of the directory fails reliably even when running as root.
    fs::write(host.directory.join("backups"), b"blocked")?;
    let config = client_config(&host.directory, address)?;
    let mut session = MediaSession::updatable(config, || Ok(image(1)));
    timeout(LINK_LOSS_DEADLINE, async {
        loop {
            match session.receive().await.context("session stopped")? {
                SessionEvent::Firmware(Ok(_)) => anyhow::bail!("prompted without a backup"),
                SessionEvent::Firmware(Err(_)) => return Ok(()),
                SessionEvent::Disconnected(reason) => anyhow::bail!("disconnected: {reason:?}"),
                _ => {}
            }
        }
    })
    .await?
}
