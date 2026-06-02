use netbird_embed::{Client, ClientOptions, ConnectionState};
use netbird_embed_spike::sse;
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

    // 1. Start the SSE server on a loopback port (0 = let OS choose)
    let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .expect("Failed to bind SSE server");
    let sse_port = listener.local_addr().expect("Failed to get SSE server port").port();
    println!("SSE server listening on 127.0.0.1:{}", sse_port);

    let sse_handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime for SSE");
        rt.block_on(async {
            axum::serve(listener, sse::routes())
                .await
                .expect("SSE server exited unexpectedly");
        });
    });

    // 2. Join the mesh
    let client = match Client::new(ClientOptions {
        setup_key: Some(setup_key),
        management_url: Some(management_url),
        device_name: Some(format!("node-a-{}", std::process::id())),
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

    let mesh_ip_raw = status.ip;
    let mesh_ip = mesh_ip_raw.split('/').next().unwrap_or(&mesh_ip_raw);
    println!("\n--- Connected ---");
    println!("Mesh IP: {}", mesh_ip_raw);

    // 3. Start reverse proxy to expose SSE server on the mesh
    let mesh_port: u16 = 8080;
    match client.start_reverse_proxy(mesh_port, &format!("127.0.0.1:{}", sse_port)) {
        Ok(()) => println!("start_reverse_proxy Ok — mesh_port={}", mesh_port),
        Err(e) => {
            eprintln!("start_reverse_proxy failed: {}", e);
            std::process::exit(1);
        }
    }

    // 4. Print the address node B needs
    println!("\nNODE_A_ADDR={}:{}", mesh_ip, mesh_port);

    // Stay running
    println!("\nNode A is running. Press Ctrl+C to stop.");
    let _ = sse_handle.join();
}
