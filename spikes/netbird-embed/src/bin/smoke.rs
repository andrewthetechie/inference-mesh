use netbird_embed::{Client, ClientOptions, ConnectionState};
use std::env;
use std::time::Duration;

fn get_env(name: &str) -> Result<String, String> {
    env::var(name).map_err(|_| format!("Missing required env var: {} (set it before running)", name))
}

fn main() {
    let setup_key = match get_env("NB_SETUP_KEY") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };

    let management_url = match get_env("NB_MANAGEMENT_URL") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };

    println!("NB_SETUP_KEY: {}...", &setup_key[..8.min(setup_key.len())]);
    println!("NB_MANAGEMENT_URL: {}", management_url);

    let client = match Client::new(ClientOptions {
        setup_key: Some(setup_key),
        management_url: Some(management_url),
        device_name: Some(format!("smoke-{}", std::process::id())),
        wireguard_port: Some(0),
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

    println!("Polling for connected state (timeout 30s)...");
    let timeout = Duration::from_secs(30);
    let interval = Duration::from_secs(1);
    let start = std::time::Instant::now();

    let status = loop {
        if start.elapsed() > timeout {
            eprintln!("Timeout: node did not connect within {} seconds", timeout.as_secs());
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

    println!("\n--- Connected ---");
    println!("Mesh IP: {}", status.ip);
    println!("State: {:?}", status.state);
    println!("Pub key: {}", status.pub_key);
    println!("FQDN: {}", status.fqdn);

    let peers = match client.peers() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to get peers: {}", e);
            std::process::exit(1);
        }
    };

    println!("\nPeers ({}):", peers.len());
    for peer in &peers {
        println!("  {} (pub_key: {})", peer.fqdn, peer.pub_key);
    }

    if status.ip.starts_with("100.") {
        println!("\nPASS: mesh IP {} is in CGNAT range 100.x.x.x", status.ip);
    } else {
        println!("\nWARN: mesh IP {} is not in expected CGNAT range 100.x.x.x", status.ip);
    }
}
