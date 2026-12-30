//! The Rust backend as a program of its own, for tests and comparisons.
use std::path::PathBuf;

fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    let value = |name: &str| args.windows(2).find(|a| a[0] == name).map(|a| a[1].clone());
    let port = |name: &str| value(name).and_then(|v| v.parse::<u16>().ok()).filter(|p| *p > 0);
    let flag = |name: &str| args.iter().any(|a| a == name);
    if flag("--once") { return xy_backend::refresh_once(&args, &value("--once").unwrap_or_else(|| "all".into())); }
    let upstream = port("--upstream").unwrap_or(0);
    let standalone = upstream == 0;
    let Some(listen) = port("--port").or_else(|| (standalone && flag("--standalone")).then_some(8790)) else {
        eprintln!("usage: xy-backend --port <listen> [--upstream <python service port>] [--standalone] [--data <toolbox data directory>]");
        std::process::exit(2);
    };
    // Installed next to the toolbox, the data directory is the one holding this program.
    let data = value("--data").map(PathBuf::from).or_else(|| std::env::current_exe().ok()?.parent().map(PathBuf::from)).expect("no data directory");
    let native_tools = if standalone { !flag("--legacy-tools") } else { flag("--native-tools") };
    let options = xy_backend::Options { native_tools, listen, upstream, data, clipboard: flag("--clipboard"), fetch: flag("--fetch"), replay: value("--replay").map(PathBuf::from), model_port: port("--model-port"), desktop: None };
    let _app = xy_backend::start(options).unwrap_or_else(|e| { eprintln!("cannot start on 127.0.0.1:{listen}: {e}"); std::process::exit(1); });
    if standalone {
        println!("xy-backend 127.0.0.1:{listen} (standalone)");
    } else {
        println!("xy-backend 127.0.0.1:{listen} -> 127.0.0.1:{upstream}");
    }
    loop { std::thread::park(); }
}
