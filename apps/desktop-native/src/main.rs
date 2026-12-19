#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! Runs the Rust-native HyprRecal desktop app on the machine's native backend.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> impl std::process::Termination {
    // The GUI is the whole product: it can print the daemon's default
    // config so scripts never need a separate daemon binary.
    if std::env::args().any(|arg| arg == "--print-default-config") {
        let config = hyprrecal_desktop_native::daemon::config::Config::default();
        match serde_json::to_string_pretty(&config) {
            Ok(rendered) => println!("{rendered}"),
            Err(error) => {
                eprintln!("could not render default config: {error}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    env_logger::init();
    platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<hyprrecal_desktop_native::App>()),
        platform::AppOptions {
            title: "HyprRecal".to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: "dev.hyprrecal".to_owned(),
            size: (1200, 780),
            ..Default::default()
        },
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!("Run this binary on macOS, Windows or Linux.");
