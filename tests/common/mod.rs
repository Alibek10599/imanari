#![allow(dead_code)]

use imanari::Project;
use imanari::ir::Compiled;
use imanari::launch::{AppProcess, LaunchOptions, Session};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const FIXTURE: &str = include_str!("../../examples/fieldwork/fieldwork.nr");
pub const SHARED_TARGET: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/nari-apps");

pub struct Built {
    pub project: Project,
    pub binary: PathBuf,
    pub compiled: Compiled,
}

pub fn scratch(name: &str) -> PathBuf {
    let dir = run_dir().join(format!("{name}-{}", imanari::random_hex(4)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_dir() -> &'static Path {
    static RUN: OnceLock<(PathBuf, std::fs::File)> = OnceLock::new();
    &RUN.get_or_init(|| {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("nari-tests");
        std::fs::create_dir_all(&root).unwrap();
        let id = format!("run-{}", imanari::random_hex(8));
        let held = std::fs::File::create_new(root.join(format!("{id}.lock"))).unwrap();
        held.lock().unwrap();
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let lock = entry.path();
            if lock.extension().is_none_or(|x| x != "lock") || lock.file_stem() == Some(id.as_ref())
            {
                continue;
            }
            let ended = std::fs::File::open(&lock).is_ok_and(|f| f.try_lock().is_ok());
            if ended {
                let dir = lock.with_extension("");
                let _ = std::process::Command::new("chmod")
                    .args(["-R", "u+w"])
                    .arg(&dir)
                    .output();
                let _ = std::fs::remove_dir_all(&dir);
                let _ = std::fs::remove_file(&lock);
            }
        }
        (root.join(id), held)
    })
    .0
}

pub fn write_project(name: &str, src: &str) -> Project {
    let dir = scratch(name);
    std::fs::write(dir.join("fieldwork.nr"), src).unwrap();
    let acceptance = dir.join("acceptance");
    std::fs::create_dir_all(&acceptance).unwrap();
    for entry in std::fs::read_dir(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/fieldwork/acceptance"
    ))
    .unwrap()
    {
        let p = entry.unwrap().path();
        std::fs::copy(&p, acceptance.join(p.file_name().unwrap())).unwrap();
    }
    Project::locate(Some(dir)).unwrap()
}

pub fn example(name: &str) -> Built {
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join(name);
    let dir = scratch(name);
    let file = format!("{name}.nr");
    let src = std::fs::read_to_string(from.join(&file)).unwrap();
    std::fs::write(dir.join(&file), &src).unwrap();
    std::fs::create_dir_all(dir.join("acceptance")).unwrap();
    for entry in std::fs::read_dir(from.join("acceptance")).unwrap() {
        let p = entry.unwrap().path();
        std::fs::copy(&p, dir.join("acceptance").join(p.file_name().unwrap())).unwrap();
    }
    for extra in ["extensions", "contracts"] {
        if from.join(extra).is_dir() {
            std::fs::create_dir_all(dir.join(extra)).unwrap();
            for entry in std::fs::read_dir(from.join(extra)).unwrap() {
                let p = entry.unwrap().path();
                std::fs::copy(&p, dir.join(extra).join(p.file_name().unwrap())).unwrap();
            }
        }
    }
    let project = Project::locate(Some(dir)).unwrap();
    let (mut compiled, _) = imanari::compile(&src, &project.file_name).expect("example compiles");
    imanari::extensions::attach(&project.dir, &mut compiled).expect("extension sources load");
    let built = imanari::pipeline::build_in(&project, &compiled, Path::new(SHARED_TARGET))
        .unwrap_or_else(|(_, d)| panic!("build failed: {d:#?}"));
    Built {
        project,
        binary: built.binary,
        compiled,
    }
}

pub fn build(name: &str, src: &str) -> Built {
    let project = write_project(name, src);
    let (compiled, _) = imanari::compile(src, &project.file_name).expect("source compiles");
    let built = imanari::pipeline::build_in(&project, &compiled, Path::new(SHARED_TARGET))
        .unwrap_or_else(|(_, d)| panic!("build failed: {d:#?}"));
    Built {
        project,
        binary: built.binary,
        compiled,
    }
}

pub fn build_as(name: &str, file: &str, src: &str) -> Built {
    let dir = scratch(name);
    std::fs::write(dir.join(file), src).unwrap();
    let project = Project::locate(Some(dir)).unwrap();
    let (compiled, _) = imanari::compile(src, &project.file_name).expect("source compiles");
    let built = imanari::pipeline::build_in(&project, &compiled, Path::new(SHARED_TARGET))
        .unwrap_or_else(|(_, d)| panic!("build failed: {d:#?}"));
    Built {
        project,
        binary: built.binary,
        compiled,
    }
}

pub const CHORES: &str = include_str!("../../examples/chores/chores.nr");

pub fn fast_chores() -> String {
    CHORES
        .replace("wait_seconds = 3600;", "wait_seconds = 1;")
        .replace("request_timeout_ms = 5000;", "request_timeout_ms = 1000;")
}

pub fn fieldwork() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| build("fieldwork", FIXTURE))
}

pub fn start(b: &Built, db: &Path, env: &[(&str, &str)]) -> Result<AppProcess, String> {
    AppProcess::start(&LaunchOptions {
        binary: b.binary.clone(),
        cwd: b.project.dir.clone(),
        database: db.to_path_buf(),
        port: 0,
        log: Some(db.with_extension("log")),
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        wrapper: Vec::new(),
    })
}

pub fn app_with_sessions(
    b: &Built,
    db: &Path,
    env: &[(&str, &str)],
) -> (AppProcess, Session, Session) {
    let app = start(b, db, env).expect("app starts");
    let (a, s) = imanari::launch::dev_sessions(app.port, &app.bootstrap).expect("dev sessions");
    (app, a, s)
}
