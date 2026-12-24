mod common;

use common::*;
use imanari::http;
use imanari::launch::{Session, TIMEOUT};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

const ERRANDS: &str = include_str!("../examples/errands/errands.nr");

fn nari(dir: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_nari"))
        .args(["--json", "--project", dir.to_str().unwrap()])
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code(),
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null),
    )
}

fn codes(r: &(Option<i32>, Value)) -> Vec<String> {
    r.1["diagnostics"]
        .as_array()
        .map(|d| {
            d.iter()
                .map(|d| d["code"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn versions(src: &str, contract: u32, oldest: u32) -> String {
    assert!(src.contains("contract_version = 1;\n    min_client_version = 1;"));
    src.replace(
        "contract_version = 1;\n    min_client_version = 1;",
        &format!("contract_version = {contract};\n    min_client_version = {oldest};"),
    )
}

#[test]
fn contracts_are_frozen_and_keep_supported_clients_working() {
    let dir = scratch("contract");
    let write = |src: &str| std::fs::write(dir.join("errands.nr"), src).unwrap();
    write(ERRANDS);

    let r = nari(&dir, &["check"]);
    assert_eq!(r.0, Some(0), "{r:?}");
    assert_eq!(codes(&r), ["W_CONTRACT_UNFROZEN"]);
    let r = nari(&dir, &["plan"]);
    assert_eq!(codes(&r), ["E_CONTRACT_UNFROZEN"], "{r:?}");
    assert_ne!(r.0, Some(0));

    let r = nari(&dir, &["contract", "freeze"]);
    assert_eq!((r.0, &r.1["written"]), (Some(0), &json!(true)), "{r:?}");
    let frozen = std::fs::read_to_string(dir.join("contracts/1.json")).unwrap();
    assert_eq!(
        frozen,
        include_str!("../examples/errands/contracts/1.json"),
        "the example's committed contract is current"
    );
    let r = nari(&dir, &["contract", "freeze"]);
    assert_eq!(r.1["written"], false);
    let r = nari(&dir, &["check"]);
    assert_eq!((r.0, codes(&r).len()), (Some(0), 0), "{r:?}");
    let shown = nari(&dir, &["contract", "show"]);
    assert_eq!(imanari::ir::canonical(&shown.1["contract"]) + "\n", frozen);

    let narrowed = ERRANDS.replacen(
        "input title {\n      type = Text;\n      min_length = 1;\n      max_length = 80;",
        "input title {\n      type = Text;\n      min_length = 1;\n      max_length = 40;",
        1,
    );
    assert_ne!(narrowed, ERRANDS);
    write(&narrowed);
    let r = nari(&dir, &["check"]);
    assert_eq!(codes(&r), ["E_CONTRACT_CHANGED"], "{r:?}");
    assert_ne!(r.0, Some(0));
    assert_eq!(
        codes(&nari(&dir, &["contract", "freeze"])),
        ["E_CONTRACT_CHANGED"],
        "a frozen contract is never rewritten"
    );

    write(&versions(&narrowed, 2, 1));
    let r = nari(&dir, &["check"]);
    assert_eq!(codes(&r), ["E_CLIENT_INCOMPATIBLE"], "{r:?}");
    let message = r.1["diagnostics"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("input title of action add_errand now accepts less"),
        "{message}"
    );

    write(&versions(&narrowed, 2, 2));
    let r = nari(&dir, &["check"]);
    assert_eq!(
        (r.0, codes(&r)),
        (Some(0), vec!["W_CONTRACT_UNFROZEN".to_string()])
    );

    let widened = ERRANDS
        .replace("max_length = 80;", "max_length = 120;")
        .replace(
            "    field owner {",
            "    field note {\n      type = Text;\n      min_length = 0;\n      max_length = 200;\n      default = \"\";\n    }\n\n    field owner {",
        );
    write(&versions(&widened, 2, 1));
    let r = nari(&dir, &["check"]);
    assert_eq!(
        (r.0, codes(&r)),
        (Some(0), vec!["W_CONTRACT_UNFROZEN".to_string()]),
        "wider inputs and new fields keep contract 1 clients working: {r:?}"
    );
    let r = nari(&dir, &["contract", "freeze"]);
    assert_eq!(r.1["contract_version"], 2);
    assert!(dir.join("contracts/2.json").is_file());
    assert_eq!(codes(&nari(&dir, &["check"])).len(), 0);

    std::fs::remove_file(dir.join("contracts/1.json")).unwrap();
    assert_eq!(codes(&nari(&dir, &["check"])), ["E_CONTRACT_MISSING"]);
}

fn list(port: u16, s: &Session, contract: Option<&str>) -> (u16, String) {
    let origin = format!("http://127.0.0.1:{port}");
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Origin", origin.as_str()),
        ("Cookie", s.cookie.as_str()),
        ("X-Nari-CSRF", s.csrf.as_str()),
    ];
    if let Some(v) = contract {
        headers.push(("X-Nari-Contract", v));
    }
    let r = http::request(
        port,
        "POST",
        "/api/actions/list_errands",
        &headers,
        b"{}",
        TIMEOUT,
    )
    .unwrap();
    let code = r.json()["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    (r.status, code)
}

#[test]
fn the_backend_serves_only_supported_client_versions() {
    let b = build_as("versions", "errands.nr", &versions(ERRANDS, 3, 2));
    let dir = scratch("versions-db");
    let (app, a, _) = app_with_sessions(&b, &dir.join("app.db"), &[]);
    assert_eq!(list(app.port, &a, None), (200, String::new()));
    assert_eq!(list(app.port, &a, Some("2")), (200, String::new()));
    assert_eq!(list(app.port, &a, Some("3")), (200, String::new()));
    assert_eq!(
        list(app.port, &a, Some("1")),
        (426, "CLIENT_TOO_OLD".to_string())
    );
    assert_eq!(
        list(app.port, &a, Some("4")),
        (400, "CLIENT_TOO_NEW".to_string())
    );
    assert_eq!(
        list(app.port, &a, Some("two")),
        (400, "INVALID_INPUT".to_string())
    );
    let health = http::request(app.port, "GET", "/_nari/health", &[], b"", TIMEOUT)
        .unwrap()
        .json();
    assert_eq!(
        (&health["contract_version"], &health["min_client_version"]),
        (&json!(3), &json!(2))
    );
}

fn required(var: &str, what: &str, ok: bool) -> bool {
    if !ok {
        assert!(
            std::env::var(var).unwrap_or_default().is_empty(),
            "{var} is set but {what}"
        );
        eprintln!("TOOLCHAIN_UNAVAILABLE: skipping the part that needs {what}");
    }
    ok
}

fn run(cmd: &mut Command, what: &str) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(
        out.status.success(),
        "{what} failed\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let p = entry.unwrap().path();
        let dest = to.join(p.file_name().unwrap());
        if p.is_dir() {
            copy_tree(&p, &dest);
        } else {
            std::fs::copy(&p, &dest).unwrap();
        }
    }
}

fn swift_works(dir: &Path) -> bool {
    let probe = dir.join("probe");
    std::fs::create_dir_all(probe.join("Sources/probe")).unwrap();
    std::fs::write(
        probe.join("Package.swift"),
        "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(name: \"probe\", targets: [.target(name: \"probe\")])\n",
    )
    .unwrap();
    std::fs::write(
        probe.join("Sources/probe/probe.swift"),
        "import Foundation\npublic let probe = Date()\n",
    )
    .unwrap();
    Command::new("swift")
        .arg("build")
        .current_dir(&probe)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn android_works() -> bool {
    let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .any(|v| std::env::var(v).is_ok_and(|p| Path::new(&p).is_dir()));
    sdk && Command::new("gradle")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn generated_clients_build_and_work_against_the_backend() {
    let b = example("errands");
    let generated = b.project.dir.join(".nari/generated");
    for file in [
        "ios/Package.swift",
        "ios/Sources/ErrandsClient/Nari.swift",
        "ios/Sources/ErrandsClient/NariUI.swift",
        "ios/Sources/ErrandsClient/Api.swift",
        "ios/Sources/ErrandsClient/Screens.swift",
        "android/build.gradle.kts",
        "android/settings.gradle.kts",
        "android/gradle.properties",
        "android/src/main/AndroidManifest.xml",
        "android/src/main/kotlin/nari/errands/Nari.kt",
        "android/src/main/kotlin/nari/errands/NariUi.kt",
        "android/src/main/kotlin/nari/errands/Api.kt",
        "android/src/main/kotlin/nari/errands/Screens.kt",
    ] {
        assert!(generated.join(file).is_file(), "{file} is generated");
    }
    assert_eq!(
        std::fs::read_to_string(generated.join("mobile/contract.json")).unwrap(),
        include_str!("../examples/errands/contracts/1.json"),
        "clients are generated from the frozen contract"
    );

    let dir = scratch("clients");
    let dead = "http://127.0.0.1:9";

    if required(
        "NARI_REQUIRE_SWIFT",
        "a working Swift toolchain",
        swift_works(&dir),
    ) {
        let app = start(&b, &dir.join("swift.db"), &[]).expect("app starts");
        let pkg = dir.join("swift-smoke");
        copy_tree(&generated.join("ios"), &pkg.join("ios"));
        std::fs::create_dir_all(pkg.join("Sources/smoke")).unwrap();
        std::fs::write(
            pkg.join("Package.swift"),
            "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(\n    name: \"smoke\",\n    platforms: [.macOS(.v14)],\n    dependencies: [.package(path: \"ios\")],\n    targets: [.executableTarget(name: \"smoke\", dependencies: [.product(name: \"ErrandsClient\", package: \"ios\")])]\n)\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("Sources/smoke/main.swift"),
            include_str!("mobile/Smoke.swift"),
        )
        .unwrap();
        run(
            Command::new("swift").arg("build").current_dir(&pkg),
            "building the generated Swift package",
        );
        run(
            Command::new(pkg.join(".build/debug/smoke"))
                .env("NARI_URL", format!("http://127.0.0.1:{}", app.port))
                .env("NARI_DEAD_URL", dead)
                .env("NARI_BOOTSTRAP", &app.bootstrap)
                .env("NARI_SCRATCH", dir.join("swift-store")),
            "the Swift client smoke scenario",
        );
        if cfg!(target_os = "macos")
            && required(
                "NARI_REQUIRE_SWIFT",
                "Xcode with the iOS SDK",
                Command::new("xcodebuild")
                    .args(["-showsdks"])
                    .output()
                    .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("iphoneos")),
            )
        {
            run(
                Command::new("xcodebuild")
                    .args([
                        "build",
                        "-scheme",
                        "ErrandsClient",
                        "-destination",
                        "generic/platform=iOS",
                        "-derivedDataPath",
                    ])
                    .arg(dir.join("xcode"))
                    .args(["CODE_SIGNING_ALLOWED=NO", "-quiet"])
                    .current_dir(pkg.join("ios")),
                "building the generated SwiftUI package for iOS",
            );
        }
    }

    if std::env::var("NARI_REQUIRE_ANDROID")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("ANDROID_NOT_REQUESTED: set NARI_REQUIRE_ANDROID=1 to build the Compose module");
    } else {
        assert!(
            android_works(),
            "NARI_REQUIRE_ANDROID is set but Gradle or the Android SDK is missing"
        );
        let app = start(&b, &dir.join("android.db"), &[]).expect("app starts");
        let module = dir.join("android");
        copy_tree(&generated.join("android"), &module);
        let tests = module.join("src/test/kotlin/nari/errands");
        std::fs::create_dir_all(&tests).unwrap();
        std::fs::write(
            tests.join("SmokeTest.kt"),
            include_str!("mobile/SmokeTest.kt"),
        )
        .unwrap();
        run(
            Command::new("gradle")
                .args(["--no-daemon", "-q", "assembleDebug", "testDebugUnitTest"])
                .current_dir(&module)
                .env("NARI_URL", format!("http://127.0.0.1:{}", app.port))
                .env("NARI_DEAD_URL", dead)
                .env("NARI_BOOTSTRAP", &app.bootstrap)
                .env("NARI_SCRATCH", dir.join("android-store")),
            "building the generated Compose module and running the Kotlin client smoke scenario",
        );
    }
}
