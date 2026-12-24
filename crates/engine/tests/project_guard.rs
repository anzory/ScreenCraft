use screencraft_core::project::{Annotation, Media, Project, RecordingMarker};
use screencraft_engine::Package;
use serde_json::json;
use std::fs;

struct Fixture(Package);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir();
        let package = Package::create_in(&root, &format!("guard-{}-{:?}", std::process::id(), std::thread::current().id())).unwrap();
        Self(package)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0.dir);
    }
}

fn example() -> Project {
    Project::from_recording("demo", Media { duration_ms: 1000., ..Default::default() })
}

#[test]
fn legacy_defaults_and_guided_fields_survive_repeated_edits() {
    let package = &Fixture::new().0;
    fs::write(package.project_path(), br#"{"name":"old","media":{"durationMs":1000},"scene":{"slices":[{"sourceEndMs":1000}]}}"#).unwrap();
    let (mut p, mut revision) = package.load_for_edit().unwrap();
    assert!(p.markers.is_empty());
    p.markers.push(RecordingMarker { timestamp_ms: 500, label: "Step one".into() });
    p.scene.slices[0].freeze = true;
    p.scene.slices[0].freeze_source_ms = Some(500.);
    p.scene.slices[0].source_end_ms = 1050.;
    p.scene.annotations.push(Annotation {
        guide_key: Some("Enter".into()), guide_slice_id: Some(p.scene.slices[0].id.clone()),
        ..Default::default()
    });
    package.save_revision(&p, &mut revision).unwrap();
    p.name = "renamed".into();
    package.save_revision(&p, &mut revision).unwrap();
    assert_eq!(package.load_for_edit().unwrap().0, p);
}

#[test]
fn unsupported_documents_are_not_silently_downgraded() {
    let package = &Fixture::new().0;
    let path = package.project_path();
    for doc in [
        json!({"version":"2.0.0"}),
        json!({"futureData":null}),
        json!({"scene":{"markers":[{"label":"fork"}]}}),
        json!({"media":{"segments":[{"screen":"extra.mp4"}]}}),
        json!({"scene":{"slices":[{"futureSpeed":1}]}}),
        json!({"config":{"cursor":{"futurePalette":"red"}}}),
    ] {
        let bytes = serde_json::to_vec(&doc).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(package.load_project().is_ok(), "metadata should remain readable");
        assert!(package.load_for_edit().is_err(), "{doc}");
        assert!(package.save_project(&example()).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    for bad in ["{", "{} trailing", r#"{"name":"a","name":"b"}"#] {
        fs::write(&path, bad).unwrap();
        assert!(package.load_for_edit().is_err());
        assert!(package.save_project(&example()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
}

#[test]
fn stale_or_deleted_project_is_not_replaced() {
    let package = &Fixture::new().0;
    package.save_project(&example()).unwrap();
    let (mut p, mut first) = package.load_for_edit().unwrap();
    let (_, mut stale) = package.load_for_edit().unwrap();
    p.name = "external edit".into();
    package.save_revision(&p, &mut first).unwrap();
    let path = package.project_path();
    let bytes = fs::read(&path).unwrap();
    assert!(package.save_revision(&example(), &mut stale).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(&path).unwrap();
    assert!(package.save_revision(&p, &mut first).is_err());
    assert!(!path.exists());
    assert!(!package.dir.join("project.json.tmp").exists());
}

#[test]
fn invalid_edit_or_pending_recovery_keeps_original_and_allows_retry() {
    let package = &Fixture::new().0;
    package.save_project(&example()).unwrap();
    let (p, mut revision) = package.load_for_edit().unwrap();
    let before = fs::read(package.project_path()).unwrap();
    let mut broken = p.clone();
    broken.scene.slices[0].time_scale = 0.;
    assert!(package.save_revision(&broken, &mut revision).is_err());
    broken.scene.slices[0].time_scale = 1.;
    broken.scene.slices[0].source_start_ms = 2000.;
    assert!(package.save_revision(&broken, &mut revision).is_err());
    broken.scene.slices[0].source_end_ms = 2500.;
    assert!(package.save_revision(&broken, &mut revision).is_err());
    broken.scene.slices.clear();
    assert!(package.save_revision(&broken, &mut revision).is_err());
    let tmp = package.dir.join("project.json.tmp");
    fs::write(&tmp, "pending").unwrap();
    assert!(package.save_revision(&p, &mut revision).is_err());
    assert_eq!(fs::read_to_string(&tmp).unwrap(), "pending");
    assert_eq!(fs::read(package.project_path()).unwrap(), before);
    fs::remove_file(tmp).unwrap();
    package.save_revision(&p, &mut revision).unwrap();
}
