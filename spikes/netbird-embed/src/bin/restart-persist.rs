use netbird_embed::{Client, ClientOptions, ConnectionState};
use std::env;
use std::time::Duration;

fn main() {
    let management_url = match env::var("NB_MANAGEMENT_URL") {
        Ok(v) => v,
        Err(_) => {
            eprintln!("Missing required env var: NB_MANAGEMENT_URL");
            std::process::exit(1);
        }
    };

    let setup_key = env::var("NB_SETUP_KEY").ok();
    let mode = if setup_key.is_some() {
        "enroll"
    } else {
        "reconnect"
    };

    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let data_dir = format!("{}/.netbird", home);
    let _ = std::fs::create_dir_all(&data_dir);
    let config_path = format!("{}/config.json", data_dir);

    let private_key = if setup_key.is_none() {
        let cfg = std::fs::read_to_string(&config_path).ok();
        cfg.and_then(|s| {
            serde_json::from_str::<serde_json::Value>(&s)
                .ok()
                .and_then(|v| v["PrivateKey"].as_str().map(String::from))
        })
    } else {
        None
    };

    let client = match Client::new(ClientOptions {
        setup_key,
        management_url: Some(management_url),
        device_name: Some(format!("persist-{}", std::process::id())),
        wireguard_port: Some(0),
        config_path: Some(config_path),
        private_key,
        ..Default::default()
    }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to create client: {}", e);
            std::process::exit(1);
        }
    };

    match client.start() {
        Ok(()) => println!("Client started"),
        Err(e) => {
            eprintln!("Failed to start client: {}", e);
            std::process::exit(1);
        }
    }

    println!("Polling for connected state (mode={}, timeout 60s)...", mode);
    let timeout = Duration::from_secs(60);
    let interval = Duration::from_secs(1);
    let start = std::time::Instant::now();

    let status = loop {
        if start.elapsed() > timeout {
            eprintln!(
                "Timeout: node did not connect within {} seconds",
                timeout.as_secs()
            );
            std::process::exit(1);
        }

        let status = match client.status() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("status poll error (will retry): {}", e);
                std::thread::sleep(interval);
                continue;
            }
        };

        if status.state == ConnectionState::Connected {
            break status;
        }

        println!(
            "  state={:?}, ip={}, management={:?}, signal={:?}",
            status.state, status.ip, status.management_state, status.signal_state
        );
        std::thread::sleep(interval);
    };

    println!("PERSIST_IP={}", status.ip);
    println!("PERSIST_PUB_KEY={}", status.pub_key);
    println!("PERSIST_FQDN={}", status.fqdn);

    let peers = match client.peers() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to get peers: {}", e);
            std::process::exit(1);
        }
    };

    println!("PERSIST_PEERS={}", peers.len());

    if status.ip.starts_with("100.") {
        println!("PASS: mesh IP {} is in CGNAT range 100.x.x.x", status.ip);
    } else {
        println!(
            "WARN: mesh IP {} is not in expected CGNAT range 100.x.x.x",
            status.ip
        );
    }
}
