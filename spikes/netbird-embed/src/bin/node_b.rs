use netbird_embed::{Client, ClientOptions, ConnectionState};
use netbird_embed_spike::diff::{self, CompareResult};
use std::time::Duration;

fn get_env(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("Missing required env var: {} (set it before running)", name))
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

    let node_a_addr = match get_env("NODE_A_ADDR") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };

    // 1. Join the mesh
    let client = match Client::new(ClientOptions {
        setup_key: Some(setup_key),
        management_url: Some(management_url),
        device_name: Some(format!("node-b-{}", std::process::id())),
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

    // Poll for connected state
    let timeout = Duration::from_secs(30);
    let interval = Duration::from_secs(1);
    let start = std::time::Instant::now();

    loop {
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
            println!("--- Connected ---");
            println!("Mesh IP: {}", status.ip);
            break;
        }

        println!(
            "  state={:?}, ip={}, management={:?}, signal={:?}",
            status.state, status.ip, status.management_state, status.signal_state
        );
        std::thread::sleep(interval);
    }

    // 2. Start proxy to reach node A's exposed service
    println!("Starting proxy to node A at {}", node_a_addr);
    let proxy_port = match client.start_proxy(&node_a_addr) {
        Ok(port) => {
            println!("Proxy listening on 127.0.0.1:{}", port);
            port
        }
        Err(e) => {
            eprintln!("Failed to start proxy to {}: {}", node_a_addr, e);
            std::process::exit(1);
        }
    };

    // 3. Fetch GET /events over the mesh proxy and capture the full body
    let url = format!("http://127.0.0.1:{}/events", proxy_port);
    println!("Fetching {} ...", url);
    let response = match reqwest::blocking::get(&url) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to connect to node A via mesh: {} (is NODE_A_ADDR reachable?)", e);
            std::process::exit(1);
        }
    };

    let bytes = match response.bytes() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed to read response body: {}", e);
            std::process::exit(1);
        }
    };

    println!("Captured {} bytes", bytes.len());

    // 4. Write captured bytes to captured.bin
    let captured_path = "captured.bin";
    if std::fs::write(captured_path, &bytes).is_err() {
        eprintln!("Failed to write captured bytes to {}", captured_path);
        std::process::exit(1);
    }
    println!("Wrote captured bytes to {}", captured_path);

    // 5. Diff against fixture
    let fixture = std::fs::read("tests/fixtures/sse_expected.txt").expect("Failed to read fixture");
    match diff::compare(&fixture, &bytes) {
        CompareResult::Equal => {
            println!("PASS: captured bytes are byte-identical to fixture");
            std::process::exit(0);
        }
        CompareResult::LengthMismatch {
            expected_len,
            actual_len,
        } => {
            eprintln!(
                "FAIL: length mismatch — expected {} bytes, got {} bytes",
                expected_len, actual_len
            );
            std::process::exit(1);
        }
        CompareResult::ContentDiff {
            offset,
            expected_len,
            actual_len,
            context,
        } => {
            eprintln!(
                "FAIL: first difference at offset {} (expected {} bytes, got {} bytes)",
                offset, expected_len, actual_len
            );
            eprintln!("Context (expected): hex = {}", context.hex);
            eprintln!("Context (expected): printable = {}", context.printable);
            std::process::exit(1);
        }
    }
}
