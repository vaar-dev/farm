use std::fs;
use std::path::Path;
use std::process::Command;

use crate::clone;
use crate::farm::{Configured, Farm};
use crate::runner::Report;
use crate::task::{Draft, Pane, Phase, State, Status, Task, slug};

fn open() -> (tempfile::TempDir, Configured) {
    let dir = tempfile::tempdir().unwrap();
    let farm = Farm::open(dir.path().to_str()).unwrap();
    (dir, farm)
}

fn add(farm: &Configured, title: &str) -> Task {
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
    let workspace = farm.workspaces().unwrap().join(format!("{id}-a"));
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

/// Loads a farm whose config.pkl is the schema amended with `settings`.
fn configure(settings: &str) -> anyhow::Result<Configured> {
    let (dir, _) = open();
    fs::write(dir.path().join("config.pkl"), format!("amends \"FarmConfig.pkl\"\n{settings}"))?;
    Farm::open(dir.path().to_str())
}

#[test]
fn config_defaults() {
    let (dir, farm) = open();
    assert_eq!(farm.workspaces().unwrap(), dir.path().join("workspaces"));
    assert_eq!(farm.config.claude.bin, "claude");
    assert!(farm.config.claude.args.is_empty());
}

#[test]
fn config_settings() {
    let farm = configure(
        r#"
        local mode = "auto"
        workspaces { dir = "/w" }
        claude { bin = "c"; args { "--permission-mode"; "\(mode)"; when (1 > 2) { "no" } } }
        "#,
    )
    .unwrap();
    assert_eq!(farm.workspaces().unwrap(), Path::new("/w"));
    assert_eq!(farm.config.claude.bin, "c");
    assert_eq!(farm.config.claude.args, ["--permission-mode", "auto"]);
    let home = configure(r#"workspaces { dir = "~/w" }"#).unwrap();
    assert_eq!(home.workspaces().unwrap(), std::env::home_dir().unwrap().join("w"));
}

/// Anything pklr lets through here is a setting farm would act on.
#[test]
fn config_mistakes_are_rejected() {
    for bad in [
        r#"workspaces { dir = "relative" }"#,
        r#"workspaces { dir = "" }"#,
        r#"workspaces { dir = 5 }"#,
        r#"workspaces = new { dir = "relative" }"#,
        r#"workspaces = null"#,
        r#"claude { bin = " " }"#,
        r#"claude { bin = 5 }"#,
        r#"claude { bin = null }"#,
        r#"claude { args { 5 } }"#,
        r#"claude { args = "x" }"#,
        r#"claude { arg { "x" } }"#,
        r#"claud { bin = "x" }"#,
        r#"extra = 1"#,
        r#"claude { bin = "x }"#,
        r#"claude {"#,
        r#"claude { bin = read("https://example.com").text }"#,
        "import \"https://example.com/x.pkl\"\nclaude { bin = x.bin }",
    ] {
        let result = configure(bad);
        let error = result.expect_err(bad);
        assert!(format!("{error:#}").contains("config.pkl"), "{bad}: {error:#}");
    }
}

#[test]
fn config_syntax_errors_have_a_line() {
    let error = configure("\nclaude { bin = \"x }\n").unwrap_err();
    assert!(format!("{error:#}").contains("config.pkl:3: "), "{error:#}");
}

#[test]
fn config_must_amend_the_schema() {
    let (dir, _) = open();
    fs::write(dir.path().join("config.pkl"), "claude { bin = \"x\" }").unwrap();
    let error = Farm::open(dir.path().to_str()).unwrap_err();
    assert!(error.to_string().contains("amends"), "{error:#}");
}

#[test]
fn schema_is_restored() {
    let (dir, _) = open();
    let schema = dir.path().join("FarmConfig.pkl");
    let original = fs::read_to_string(&schema).unwrap();
    fs::write(&schema, "outdated").unwrap();
    Farm::open(dir.path().to_str()).unwrap();
    assert_eq!(fs::read_to_string(&schema).unwrap(), original);
}

#[test]
fn hooks_dont_need_a_valid_config() {
    let (dir, farm) = open();
    let id = add(&farm, "a").id;
    fs::write(dir.path().join("config.pkl"), "broken {").unwrap();
    assert!(Farm::open(dir.path().to_str()).is_err());
    Farm::at(dir.path().to_str()).unwrap().hook(id, Report::Idle, "{}".as_bytes()).unwrap();
    assert_eq!(farm.task(id).unwrap().status.phase, Phase::Idle);
}

#[test]
fn finishing_records_when() {
    let (_dir, farm) = open();
    let id = add(&farm, "a").id;
    assert_eq!(farm.task(id).unwrap().finished_at(), None);
    farm.finish(id).unwrap();
    let task = farm.task(id).unwrap();
    assert!(task.finished.is_some() && task.finished_at() == task.finished);
    farm.reopen(id).unwrap();
    let task = farm.task(id).unwrap();
    assert_eq!((task.finished, task.finished_at()), (None, None));
}

#[test]
fn old_done_tasks_without_a_finish_time_use_their_last_activity() {
    let t: Task = serde_json::from_str(
        r#"{"id":1,"title":"a","state":"done","created":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(t.finished_at(), Some("2026-01-01T00:00:00Z".parse().unwrap()));
}

#[test]
fn clean_removes_only_old_done_tasks() {
    let (_dir, farm) = open();
    let days_ago = |id: u32, days: i64| {
        farm.update(id, |t| {
            t.state = State::Done;
            t.finished = Some(jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days));
            Ok(())
        })
        .unwrap()
    };
    let old = add(&farm, "old").id;
    days_ago(old, 30);
    let recent = add(&farm, "recent").id;
    days_ago(recent, 2);
    let todo = add(&farm, "todo").id;
    // Done long ago, but its workspace has work in it.
    let kept = add(&farm, "kept").id;
    days_ago(kept, 30);
    let workspace = farm.workspaces().unwrap().join(format!("{kept}-kept"));
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("notes"), "x").unwrap();
    farm.update(kept, |t| {
        t.workspace = Some(workspace.clone());
        Ok(())
    })
    .unwrap();

    let tasks = farm.tasks().unwrap();
    let ids = |tasks: Vec<&Task>| tasks.iter().map(|t| t.id).collect::<Vec<_>>();
    assert_eq!(ids(farm.stale(&tasks, None)), [old, kept]);
    assert_eq!(ids(farm.stale(&tasks, Some(1))), [old, recent, kept]);

    let cleaned = farm.clean(&ids(farm.stale(&tasks, None)), false);
    assert_eq!(cleaned.removed, [old]);
    assert_eq!(cleaned.kept.iter().map(|k| k.0).collect::<Vec<_>>(), [kept]);
    assert!(workspace.exists());
    let left: Vec<u32> = farm.tasks().unwrap().iter().map(|t| t.id).collect();
    assert_eq!(left, [recent, todo, kept]);
}

#[test]
fn cleanup_days() {
    let (_dir, farm) = open();
    assert_eq!(farm.config.cleanup.days, 14);
    assert_eq!(configure("cleanup { days = 3 }").unwrap().config.cleanup.days, 3);
    for bad in ["cleanup { days = 0 }", "cleanup { days = -1 }", "cleanup { days = 1.5 }"] {
        assert!(configure(bad).is_err(), "{bad}");
    }
}
