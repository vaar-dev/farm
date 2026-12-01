use std::fs;
use std::path::Path;
use std::process::Command;

use crate::clone;
use crate::farm::Farm;
use crate::runner::Report;
use crate::task::{Draft, Pane, Phase, State, Status, Task, slug};

fn open() -> (tempfile::TempDir, Farm) {
    let dir = tempfile::tempdir().unwrap();
    let farm = Farm::open(dir.path().to_str()).unwrap();
    (dir, farm)
}

fn add(farm: &Farm, title: &str) -> Task {
    farm.add_task(Draft::new(title, "", vec![])).unwrap()
}

#[test]
fn ids_are_not_reused() {
    let (_dir, farm) = open();
    let a = add(&farm, "a");
    fs::remove_dir_all(farm.task_dir(a.id)).unwrap();
    assert_ne!(add(&farm, "b").id, a.id);
}

#[test]
fn concurrent_adds() {
    let (_dir, farm) = open();
    std::thread::scope(|s| {
        for _ in 0..20 {
            s.spawn(|| add(&farm, "t"));
        }
    });
    assert_eq!(farm.tasks().unwrap().len(), 20);
}

#[test]
fn unknown_settings_are_rejected() {
    let (dir, _farm) = open();
    fs::write(dir.path().join("config.toml"), "workspace_dir = 'x'").unwrap();
    assert!(Farm::open(dir.path().to_str()).is_err());
}

#[test]
fn repo_names() {
    let (_dir, farm) = open();
    for (url, want) in [
        ("git@github.com:me/app.git", "app"),
        ("https://x.test/me/web/", "web"),
        ("host:solo", "solo"),
    ] {
        assert_eq!(farm.add_repo(None, url).unwrap().name, want);
    }
    for (name, url) in [("..", "u"), ("a/b", "u"), ("", "--upload-pack=x"), ("APP", "u")] {
        assert!(farm.add_repo(Some(name), url).is_err(), "accepted {name:?} {url:?}");
    }
}

#[test]
fn tasks_round_trip() {
    let (_dir, farm) = open();
    let id = add(&farm, "a").id;
    assert_eq!(farm.task(id).unwrap().pane, None);
    let pane = Pane { session: "s".into(), block: "b".into() };
    farm.update(id, |t| {
        t.pane = Some(pane.clone());
        t.state = State::Active;
        Ok(())
    })
    .unwrap();
    assert_eq!(farm.task(id).unwrap().pane, Some(pane));
}

/// The Go version's files, which spell the same fields and leave out empty ones.
#[test]
fn reads_existing_files() {
    let s: Status = serde_json::from_str(
        r#"{"phase":"failed","detail":"cloning bad: exit status 1","updated":"2026-12-01T16:39:22.027977+11:00"}"#,
    )
    .unwrap();
    assert_eq!(s.phase, Phase::Failed("cloning bad: exit status 1".into()));
    let s: Status =
        serde_json::from_str(r#"{"phase":"cloning","updated":"2026-12-01T16:39:22+11:00"}"#)
            .unwrap();
    assert_eq!(s.phase, Phase::Cloning(None));
    let t: Task = serde_json::from_str(
        r#"{"id":1,"title":"a","body":"","repos":["x"],"state":"active","workspace":"/w/1-a",
            "rex_session":"s","rex_block":"b","created":"2026-12-01T16:39:22.027977+11:00"}"#,
    )
    .unwrap();
    assert_eq!(t.pane.unwrap().block, "b");
}

#[test]
fn every_phase_round_trips() {
    for phase in [
        Phase::None,
        Phase::Cloning(None),
        Phase::Cloning(Some("r".into())),
        Phase::Starting,
        Phase::Working,
        Phase::Blocked,
        Phase::Idle,
        Phase::Stopped,
        Phase::Failed("why".into()),
    ] {
        let status = Status { phase: phase.clone(), ..Status::default() };
        let json = serde_json::to_string(&status).unwrap();
        let back: Status = serde_json::from_str(&json).unwrap();
        assert_eq!(back.phase, phase, "{json}");
        assert!(json.contains(&format!(r#""phase":"{}""#, phase.label())), "{json}");
    }
}

#[test]
fn hooks_update_status() {
    let (_dir, farm) = open();
    let id = add(&farm, "a").id;
    let hook = |id, report, json: &str| farm.hook(id, report, json.as_bytes());
    hook(id, Report::Working, r#"{"hook_event_name":"UserPromptSubmit","session_id":"s1"}"#)
        .unwrap();
    hook(id, Report::Idle, r#"{"hook_event_name":"Stop","session_id":"s2"}"#).unwrap();
    let status = farm.task(id).unwrap().status;
    assert_eq!(status.phase, Phase::Idle);
    assert_eq!(status.claude_session.as_deref(), Some("s1"));
    assert!(hook(99, Report::Idle, "{}").is_err());
    assert!(!farm.task_dir(99).exists(), "a late hook recreated a removed task");
}

#[test]
fn slugs() {
    assert_eq!(slug("Fix the 'login' $HOME bug!"), "fix-the-login-home-bug");
    assert_eq!(slug("日本語"), "");
    assert!(slug(&"long title ".repeat(20)).len() <= 40);
}

#[test]
fn remove_protects_work() {
    let (_dir, farm) = open();
    let id = add(&farm, "a").id;
    let set = |path: &Path| {
        farm.update(id, |t| {
            t.workspace = Some(path.into());
            Ok(())
        })
        .unwrap()
    };
    let workspace = farm.workspaces.join(format!("{id}-a"));
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("notes"), "x").unwrap();
    set(&workspace);
    assert!(farm.remove(id, false).is_err());
    assert!(workspace.exists(), "removed unsaved work");
    set(&farm.home);
    assert!(farm.remove(id, true).is_err());
    assert!(farm.home.exists(), "deleted a directory that isn't a workspace");
    set(&workspace);
    farm.remove(id, true).unwrap();
    assert!(!workspace.exists() && farm.task(id).is_err());
}

#[test]
fn unsaved_sees_unpushed_changes() {
    if Command::new("jj").arg("--version").output().is_err() {
        return;
    }
    let (dir, farm) = open();
    let sh = |script: &str| {
        let out =
            Command::new("sh").args(["-ec", script]).current_dir(dir.path()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    sh(
        r#"git init -q -b main o; cd o; git -c user.name=t -c user.email=t@t commit -q --allow-empty -m r
        cd ..; mkdir ws; jj git clone "$PWD/o" ws/r"#,
    );
    let mut task = add(&farm, "a");
    task.workspace = Some(dir.path().join("ws"));
    assert_eq!(farm.unsaved(&task), Vec::<String>::new());
    sh("echo x > ws/r/f");
    assert_eq!(farm.unsaved(&task).len(), 1);
}

#[test]
fn clones_keep_the_remotes_hash_format() {
    if Command::new("jj").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let sh = |script: &str| {
        let out = Command::new("sh").args(["-ec", script]).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    for format in ["sha1", "sha256"] {
        sh(&format!(
            "git init -q -b main --object-format={format} full-{format}
            git -C full-{format} -c user.name=t -c user.email=t@t commit -q --allow-empty -m r
            git init -q --bare --object-format={format} empty-{format}"
        ));
        for remote in [format!("full-{format}"), format!("empty-{format}")] {
            let dest = dir.path().join(format!("clone-{remote}"));
            clone::clone(dir.path().join(&remote).to_str().unwrap(), &dest).unwrap();
            let got = sh(&format!("git -C clone-{remote} rev-parse --show-object-format"));
            assert_eq!(got, format, "{remote}");
        }
    }
    let missing = dir.path().join("missing");
    assert!(clone::clone(missing.to_str().unwrap(), &dir.path().join("x")).is_err());
}
