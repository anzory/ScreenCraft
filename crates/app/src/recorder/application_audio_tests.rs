use super::*;

#[test]
fn legacy_audio_is_preserved_and_exclusive_scope_never_widens() {
    let mut prefs: Prefs = serde_json::from_str(r#"{"system_audio":true}"#).unwrap();
    let mut panel = Recorder::new(&egui::Context::default(), &prefs);
    assert!(!prefs.application_audio);
    assert_eq!(panel.device_audio(&prefs), Ok(DeviceAudio::System));
    prefs.system_audio = false;
    assert_eq!(panel.device_audio(&prefs), Ok(DeviceAudio::Off));
    // Prioritize isolation even if a hand-edited file enables both fields.
    prefs.system_audio = true;
    prefs.application_audio = true;
    for mode in [
        Mode::Display,
        Mode::Area,
        Mode::Camera,
        Mode::PrivateDesktop,
    ] {
        panel.mode = mode;
        assert_eq!(panel.device_audio(&prefs), Ok(DeviceAudio::Off));
        assert!(!panel.sys_items(&prefs).iter().any(|i| matches!(
            i,
            MenuItem::Item {
                action: MenuAction::AppAudio,
                ..
            }
        )));
    }
    panel.mode = Mode::Window;
    assert!(panel.device_audio(&prefs).is_err());
    panel.window = Some(42);
    assert!(panel.device_audio(&prefs).is_err());
    panel.window_pid = Some(0);
    assert!(panel.device_audio(&prefs).is_err());
    panel.window_pid = Some(123);
    if screencraft_audio::process::check_support().is_ok() {
        assert_eq!(
            panel.device_audio(&prefs),
            Ok(DeviceAudio::Application(123))
        );
        panel.window_pid = Some(456);
        assert_eq!(
            panel.device_audio(&prefs),
            Ok(DeviceAudio::Application(456))
        );
    } else {
        assert!(panel.device_audio(&prefs).is_err());
    }
    let items = panel.sys_items(&prefs);
    assert_eq!(
        items
            .iter()
            .filter(|i| matches!(i, MenuItem::Item { checked: true, .. }))
            .count(),
        1
    );
    assert!(items
        .iter()
        .any(|i| matches!(i,MenuItem::Item {label,checked:true,..} if label=="Selected app only")));
}

#[test]
fn application_audio_fails_closed_before_creating_a_project() {
    let prefs = Prefs {
        system_audio: false,
        application_audio: true,
        microphone: false,
        camera: false,
        recordings_dir: std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()),
        ..Default::default()
    };
    let mut panel = Recorder::new(&egui::Context::default(), &prefs);
    panel.mode = Mode::Window;
    let setup = panel.capture_setup(&prefs);
    assert!(setup.source_error.is_some());
    assert!(!setup.system_audio);
    assert_ne!(setup.audio_scope.as_deref(), Some("system"));
    assert!(panel.build_options(&prefs, false).is_err());
    assert!(panel.build_options(&prefs, true).is_err());
    assert!(!prefs.recordings_dir.exists());
}
