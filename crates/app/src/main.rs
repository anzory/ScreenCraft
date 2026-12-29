#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod diagnostics;

/// The app icon (the same artwork as the bundle's), so the Dock never shows a default one.
fn icon() -> eframe::egui::IconData {
    let dec = png::Decoder::new(std::io::Cursor::new(include_bytes!("../icon.png").as_slice()));
    let mut r = dec.read_info().expect("icon");
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).expect("icon frame");
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => buf[..info.buffer_size()].chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        _ => vec![0; (info.width * info.height * 4) as usize],
    };
    eframe::egui::IconData { rgba, width: info.width, height: info.height }
}

#[cfg(windows)]
struct Launch {
    owner: Option<screencraft_control::instance::Instance>,
    hidden: bool,
    background: bool,
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StartMode {
    Manual,
    Login,
    Tray,
}

#[cfg(windows)]
#[derive(PartialEq, Eq, Debug)]
enum LaunchAction {
    ShowExisting,
    LeaveExisting,
    Create { hidden: bool },
}

#[cfg(windows)]
fn launch_action(
    mode: StartMode,
    primary: bool,
    prefs: screencraft::prefs::TrayPrefs,
    developer: bool,
) -> LaunchAction {
    // A login entry or concurrent MCP launch must never raise an existing panel.
    if !primary {
        if mode != StartMode::Manual {
            return LaunchAction::LeaveExisting;
        }
        if prefs.single_instance {
            return LaunchAction::ShowExisting;
        }
    }
    let hidden = mode == StartMode::Tray
        || (primary && prefs.start_hidden && (mode == StartMode::Login || !developer));
    LaunchAction::Create { hidden }
}

#[cfg(windows)]
fn launch() -> std::io::Result<Option<Launch>> {
    use screencraft_control::instance;
    let mode = if std::env::args_os().skip(1).any(|a| a == "--tray") {
        StartMode::Tray
    } else if std::env::args_os().skip(1).any(|a| a == "--startup") {
        StartMode::Login
    } else {
        StartMode::Manual
    };
    let prefs = screencraft::prefs::Prefs::load().tray;
    let owner = instance::Instance::claim()?;
    let developer = ["SCREENCRAFT_SHOT", "SCREENCRAFT_AUTORECORD", "SCREENCRAFT_OPEN"]
        .iter().any(|k| std::env::var_os(k).is_some());
    let action = launch_action(mode, owner.is_some(), prefs, developer);
    log::info!(target: "screencraft", "launch {mode:?}, {action:?}");
    match action {
        LaunchAction::LeaveExisting => Ok(None),
        LaunchAction::ShowExisting => {
            instance::show_panel()?;
            Ok(None)
        }
        LaunchAction::Create { hidden } => Ok(Some(Launch {
            owner, hidden, background: mode != StartMode::Manual,
        })),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{launch_action, LaunchAction::*, StartMode::*};
    use screencraft::prefs::TrayPrefs;

    #[test]
    fn tray_background_launch_never_raises_or_duplicates_a_running_app() {
        for single_instance in [true, false] {
            let prefs = TrayPrefs { single_instance, ..TrayPrefs::default() };
            for mode in [Login, Tray] {
                assert_eq!(launch_action(mode, false, prefs, false), LeaveExisting);
            }
            let manual = if single_instance { ShowExisting } else { Create { hidden: false } };
            assert_eq!(launch_action(Manual, false, prefs, false), manual);
        }
    }

    #[test]
    fn tray_mcp_start_is_hidden_and_login_respects_the_user_setting() {
        for start_hidden in [true, false] {
            let prefs = TrayPrefs { start_hidden, ..TrayPrefs::default() };
            assert_eq!(launch_action(Manual, true, prefs, false), Create { hidden: start_hidden });
            for developer in [true, false] {
                assert_eq!(launch_action(Tray, true, prefs, developer), Create { hidden: true });
                assert_eq!(launch_action(Login, true, prefs, developer), Create { hidden: start_hidden });
            }
        }
    }
}

fn main() -> eframe::Result {
    #[cfg(windows)]
    diagnostics::start();
    let result = run();
    #[cfg(windows)]
    {
        match &result {
            Ok(()) => log::info!(target: "screencraft", "normal exit"),
            Err(error) => log::error!(target: "screencraft", "{}", diagnostics::failure_reason(error)),
        }
        log::logger().flush();
    }
    result
}

fn run() -> eframe::Result {
    let viewport = screencraft::app::recorder_viewport().with_icon(icon());
    #[cfg(windows)]
    let Some(launch) = launch().map_err(|e| eframe::Error::AppCreation(e.into()))? else {
        return Ok(());
    };
    #[cfg(windows)]
    // winit reuses this flag on later style changes too. In particular switching
    // to the MCP indicator after a tray restore must not activate the recorder.
    let viewport = viewport.with_active(false);
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        #[cfg(windows)]
        wgpu_options: {
            use eframe::egui_wgpu::{wgpu::Dx12SwapchainKind, WgpuConfiguration, WgpuSetup};
            let mut config = WgpuConfiguration::default();
            if let WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup {
                // A plain DX12 HWND swap chain only supports opaque surfaces.
                setup.instance_descriptor.backend_options.dx12.presentation_system = Dx12SwapchainKind::DxgiFromVisual.with_env();
            }
            config
        },
        ..Default::default()
    };
    eframe::run_native("ScreenCraft", options, Box::new(|cc| {
        #[cfg(windows)]
        let app = screencraft::app::App::new_windows(cc, launch.owner, launch.hidden, launch.background)?;
        #[cfg(not(windows))]
        let app = screencraft::app::App::new(cc);
        Ok(Box::new(app))
    }))
}
