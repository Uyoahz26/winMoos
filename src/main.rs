#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod brand;
mod config;
mod engine;
mod runtime;
mod ui;
mod update;

use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--selftest" | "--status" | "--record" | "--shutdown" | "--help" | "--version"
        )
    });
    if cli {
        // SAFETY: attaches only this process to an existing parent console, if any.
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(u32::MAX);
        }
    }
    let result = match args.first().map(String::as_str) {
        Some("--settings") => ui::run().map_err(|e| e.to_string()),
        Some("--selftest") => selftest(&args),
        Some("--status") => show_response(runtime::Request::GetStatus),
        Some("--shutdown") => show_response(runtime::Request::Shutdown),
        Some("--record") => runtime::run(true),
        Some("--version") => {
            println!("winMoos {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help") => {
            println!("winMoos\n  (no args)     tray background; opens settings on first launch\n  --settings    open settings only\n  --background  tray only\n  --selftest [--output NEW_PATH]  engine simulation, never injects mouse input\n  --version     print application version\n  --status      print backend status\n  --shutdown    cleanly exit backend\n  --record      bounded diagnostic recording; never swallows input");
            Ok(())
        }
        None | Some("--background") => runtime::run(false),
        Some(other) => Err(format!("未知参数：{other}；使用 --help 查看帮助")),
    };
    if let Err(error) = result {
        if cli {
            eprintln!("winMoos: {error}");
        } else {
            let text: Vec<u16> = format!("winMoos 无法继续：\n{error}")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let title: Vec<u16> = "winMoos".encode_utf16().chain(Some(0)).collect();
            // SAFETY: both strings are owned, NUL-terminated, and live through the call.
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    std::ptr::null_mut(),
                    text.as_ptr(),
                    title.as_ptr(),
                    windows_sys::Win32::UI::WindowsAndMessaging::MB_OK
                        | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
                );
            }
        }
        std::process::exit(1);
    }
}

fn show_response(request: runtime::Request) -> Result<(), String> {
    let response = runtime::request(&request)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&response).map_err(|e| e.to_string())?
    );
    if response.ok {
        Ok(())
    } else {
        Err(response.message)
    }
}

fn selftest(args: &[String]) -> Result<(), String> {
    use std::fmt::Write as _;
    let mut report = String::from("winMoos deterministic engine simulation (no hooks or injected input)\nrate_notches_per_sec,input_units,output_units,peak_gain,peak_rate,settle_ms\n");
    for rate in [2_u64, 8, 25] {
        let config = config::Config::default();
        let mut axis = engine::Axis::default();
        let start = Instant::now();
        let interval = 1000 / rate;
        let mut next = 0;
        let mut sent = 0;
        let mut output: i64 = 0;
        let mut peak: f64 = 1.0;
        let mut peak_rate: f64 = 0.0;
        let mut settled = 0;
        for ms in 0..=(20 * interval + 2000) {
            let now = start + Duration::from_millis(ms);
            if sent < 20 && ms >= next {
                axis.push(120.0, now, &config);
                next += interval;
                sent += 1;
            }
            output += i64::from(axis.tick(now, &config));
            peak = peak.max(axis.gain());
            peak_rate = peak_rate.max(axis.rate());
            if sent == 20 && !axis.active() {
                settled = ms.saturating_sub(19 * interval);
                break;
            }
        }
        writeln!(
            &mut report,
            "{rate},2400,{output},{peak:.3},{peak_rate:.3},{settled}"
        )
        .map_err(|e| e.to_string())?;
        if output <= 0 || axis.active() {
            return Err(format!("引擎在 {rate} 格/秒下未正常收敛"));
        }
    }
    report.push_str("\nThis is an algorithm check, not an OS input-latency or application-compatibility measurement.\n");
    print!("{report}");
    if let Some(index) = args.iter().position(|a| a == "--output") {
        use std::io::Write as _;
        let path = args.get(index + 1).ok_or("--output 后需要文件路径")?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("无法创建诊断报告（不会覆盖已有文件）：{e}"))?;
        file.write_all(report.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
