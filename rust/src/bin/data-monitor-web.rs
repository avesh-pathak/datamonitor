//! Standalone landing-page server (the Rust rewrite of `web/`).
//! Usage: data-monitor-web [--addr HOST:PORT | --port N]   (default 127.0.0.1:3000)

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("data-monitor-web [--addr HOST:PORT | --port N]  (default 127.0.0.1:3000)");
        return;
    }
    let find = |flag: &str| {
        args.windows(2)
            .find(|w| w[0] == flag)
            .map(|w| w[1].clone())
    };
    let addr = find("--addr")
        .or_else(|| find("--port").map(|p| format!("127.0.0.1:{p}")))
        .or_else(|| std::env::var("DM_WEB_ADDR").ok())
        .unwrap_or_else(|| "127.0.0.1:3000".to_string());
    if let Err(e) = data_monitor::webserver::serve(&addr) {
        eprintln!("data-monitor-web failed: {e}");
        std::process::exit(1);
    }
}
