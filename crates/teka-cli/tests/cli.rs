mod common;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::Duration,
};
use teka::tpk::{Architecture, Component, ComponentType, Manifest};
use teka_cli::{
    build::{single_package, validate_apps},
    deploy::check_logs,
    device::{canonical_url, normalize_arch, DeviceClient},
};
use tempfile::TempDir;

fn apps_flake(dir: &Path) {
    fs::create_dir(dir.join("bin")).unwrap();
    fs::create_dir(dir.join(".git")).unwrap();
    fs::write(dir.join("flake.nix"), "{}").unwrap();
    script(&dir.join("bin/nix"), NIX_MOCK);
    for (target, arch) in [
        ("x86_64-linux", Architecture::X86_64),
        ("aarch64-linux", Architecture::Aarch64),
    ] {
        for app in ["app", "hello-world"] {
            app_package(
                &dir.join("packages").join(target),
                &format!("{app}.tpk"),
                arch,
                &[app],
            );
        }
    }
}

fn script(path: &Path, text: &str) {
    fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn app_package(dir: &Path, name: &str, arch: Architecture, apps: &[&str]) -> std::path::PathBuf {
    fs::create_dir_all(dir).unwrap();
    let source = tempfile::tempdir_in(dir).unwrap();
    let mut components = Vec::new();
    let mut files = BTreeMap::new();
    for app in apps {
        let raw = source.path().join(format!("{app}.raw"));
        fs::write(&raw, b"test app image".repeat(256)).unwrap();
        let image = teka::tpk::file_descriptor(&raw, &format!("{app}.raw")).unwrap();
        files.insert(image.path.clone(), raw);
        components.push(Component {
            kind: ComponentType::App,
            id: (*app).into(),
            version: "test".into(),
            root_hash: "a".repeat(64),
            image,
            uki: None,
        });
    }
    let manifest = Manifest {
        format: 1,
        bao_root: None,
        arch,
        components,
    };
    let path = dir.join(name);
    let (key, certificate) = common::tpk_signing(false);
    teka::tpk::pack(
        &mut fs::File::create(&path).unwrap(),
        &manifest,
        &files,
        &key,
        &certificate,
    )
    .unwrap();
    path
}

fn os_package(dir: &Path, name: &str, arch: Architecture) -> std::path::PathBuf {
    fs::create_dir_all(dir).unwrap();
    let source = tempfile::tempdir_in(dir).unwrap();
    let image = source.path().join("os.raw");
    let uki = source.path().join("os.efi");
    fs::write(&image, b"OS image".repeat(512)).unwrap();
    fs::write(&uki, b"UKI".repeat(1024)).unwrap();
    let manifest = Manifest {
        format: 1,
        bao_root: None,
        arch,
        components: vec![Component {
            kind: ComponentType::Os,
            id: "device".into(),
            version: "test".into(),
            root_hash: "a".repeat(64),
            image: teka::tpk::file_descriptor(&image, "os.raw").unwrap(),
            uki: Some(teka::tpk::file_descriptor(&uki, "os.efi").unwrap()),
        }],
    };
    let path = dir.join(name);
    let (key, certificate) = common::tpk_signing(true);
    teka::tpk::pack(
        &mut fs::File::create(&path).unwrap(),
        &manifest,
        &BTreeMap::from([("os.raw".into(), image), ("os.efi".into(), uki)]),
        &key,
        &certificate,
    )
    .unwrap();
    path
}

fn corrupt_package(path: &Path, member: usize) {
    let mut file = fs::File::open(path).unwrap();
    let package = teka::tpk::read(&mut file).unwrap();
    let mut bytes = fs::read(path).unwrap();
    let member = &package.members[member];
    let envelope = 16 + u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let offset = envelope + (member.offset + member.size - 1) as usize;
    bytes[offset] ^= 1;
    fs::write(path, bytes).unwrap();
}

const NIX_MOCK: &str = r#"if [ "$1 $2" = "flake metadata" ]; then
    printf '{"revision":"0123456789012345678901234567890123456789","url":"github:ouster-lidar/teka-sdk/0123456789012345678901234567890123456789"}'
    exit
fi
if [ "$1 $2" = "flake new" ]; then
    cp -R -- "$TEKA_MOCK_EXAMPLE_SOURCE/." "$6"
    exit
fi
if [ "$1 $2" = "flake lock" ]; then
    printf '{"nodes":{"root":{"inputs":{}}},"root":"root","version":7}\n' > flake.lock
    exit
fi
if [ "$1" = build ]; then
    cat >/dev/null
    printf '%s\n' "$@" >> calls
    for arg in "$@"; do
        case "$prev" in
            --out-link) out=$arg ;;
            appIds) names=$(printf '%s' "$arg" | tr -d '[]"' | tr ',' ' ') ;;
            targetSystems) targets=$(printf '%s' "$arg" | tr -d '[]"' | tr ',' ' ') ;;
        esac
        prev=$arg
    done
    set -- $targets
    test "$#" -gt 0 && test -n "$names" || exit 1
    rm -rf "$out"
    if [ "$#" -gt 1 ]; then
        store="$TEKA_MOCK_PACKAGES/teka-multi"
        rm -rf "$store"
        mkdir -p "$store"
        ln -s "$store" "$out"
    fi
    for target in "$@"; do
        root=$out
        if [ "$#" -gt 1 ]; then
            root="$out/$target"
        fi
        for name in $names; do
            mkdir -p "$root/$name"
            cp "$TEKA_MOCK_PACKAGES/$target/$name.tpk" "$root/$name/app.tpk"
        done
    done
elif [ "$2" = --raw ]; then
    printf '%s' "${MOCK_SYSTEM:-x86_64-linux}"
else
    case "$*" in
        *flake.templates*) printf '{"names":["default","hello-world"],"is_sdk":true}' ;;
        *) printf '{"app":null,"hello-world":null}' ;;
    esac
fi"#;

fn cli(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_teka"));
    c.env("TEKA_BUILD_VM", "never");
    c.env_remove("TEKA_HOST")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env_remove("TEKA_BOX")
        .env_remove("TEKA_PASSWORD")
        .env_remove("TEKA_APPS_FLAKE_ROOT")
        .env("TEKA_POST_DEPLOY_SEC", "0")
        .env("TEKA_LOG_SEC", "2")
        .env("TEKA_MOCK_PACKAGES", dir.join("packages"))
        .env("TEKA_MOCK_EXAMPLE_SOURCE", dir.join("example-source"))
        .env(
            "PATH",
            std::env::join_paths([dir.join("bin")].into_iter().chain(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            )))
            .unwrap(),
        )
        .current_dir(dir);
    c
}

#[test]
fn cross_targets_and_artifacts() {
    assert_eq!(normalize_arch("ARM64").unwrap(), "aarch64");
    assert!(normalize_arch("riscv64").is_err());
    let d = TempDir::new().unwrap();
    assert!(single_package(d.path()).is_err());
    fs::write(d.path().join("app.tpk"), b"data").unwrap();
    assert_eq!(
        single_package(d.path()).unwrap().file_name().unwrap(),
        "app.tpk"
    );
    fs::write(d.path().join("other.tpk"), b"data").unwrap();
    assert!(single_package(d.path()).is_err());
    assert!(check_logs("status=203/EXEC").is_err());
    assert!(check_logs("libnvidia-glcore.so.550 cannot open shared object file").is_err());
    assert!(check_logs("hello world").is_ok());
    assert!(validate_apps(&["app".into(), "app".into()]).is_err());
}

struct Request {
    line: String,
    headers: String,
    body: Vec<u8>,
}
fn serve(
    replies: Vec<(&'static str, &'static str)>,
) -> (String, std::thread::JoinHandle<Vec<Request>>) {
    serve_with_hook(replies, |_| {})
}

fn serve_with_hook(
    replies: Vec<(&'static str, &'static str)>,
    mut before_reply: impl FnMut(usize) + Send + 'static,
) -> (String, std::thread::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (index, (status, body)) in replies.into_iter().enumerate() {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut data = Vec::new();
            let header_end = loop {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                data.push(byte[0]);
                if data.ends_with(b"\r\n\r\n") {
                    break data.len();
                }
            };
            let headers = String::from_utf8(data[..header_end].to_vec()).unwrap();
            let size = headers
                .lines()
                .find_map(|s| {
                    s.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .map(|s| s.parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            let mut payload = vec![0; size];
            socket.read_exact(&mut payload).unwrap();
            requests.push(Request {
                line: headers.lines().next().unwrap().into(),
                headers,
                body: payload,
            });
            before_reply(index);
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nSet-Cookie: session=test; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        requests
    });
    (address, handle)
}
fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn device_urls_default_scheme_and_preserve_port_and_base_path() {
    for scheme in ["http", "https"] {
        for suffix in ["", "/"] {
            let client =
                DeviceClient::new(&format!("{scheme}://device.local:8443/proxy{suffix}")).unwrap();
            assert_eq!(
                client.endpoint("api/v1/auth/status").unwrap().as_str(),
                format!("{scheme}://device.local:8443/proxy/api/v1/auth/status")
            );
        }
    }
    for (host, expected) in [
        ("HTTP://BOX.LOCAL:80/base///", "http://box.local/base/"),
        ("HTTPS://BOX.LOCAL:443/base", "https://box.local/base/"),
        ("device.local", "http://device.local/"),
        ("device.local/proxy/", "http://device.local/proxy/"),
        ("device.local:8443/proxy", "http://device.local:8443/proxy/"),
    ] {
        assert_eq!(canonical_url(host).unwrap(), expected);
        let client = DeviceClient::new(host).unwrap();
        assert_eq!(client.endpoint("").unwrap().as_str(), expected);
    }
    for url in [
        "http://",
        "http://@box/",
        "http:////@box/",
        "http:@box/",
        "box?token=x",
        "box#x",
        "ftp://device.local",
        "https://user:secret@device.local",
        "https://device.local?token=secret",
        "https://device.local#fragment",
    ] {
        assert!(DeviceClient::new(url).is_err(), "{url}");
        assert!(canonical_url(url).is_err(), "{url}");
    }
}

#[test]
fn authenticated_install_streams_with_cookie_and_profile() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let package = d.path().join("packages/x86_64-linux/app.tpk");
    let (url, server) = serve(vec![
        ("200 OK", r#"{"enforcement":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"success":true,"app_id":"runtime-app"}"#),
        ("200 OK", "hello world"),
    ]);
    let output = cli(d.path())
        .env("TEKA_PASSWORD", "secret")
        .env("TEKA_BOX", &url)
        .args(["app", "deploy", "app", "--profile", "a b", "--remove"])
        .output()
        .unwrap();
    success(&output);
    let requests = server.join().unwrap();
    assert_eq!(requests[1].line, "POST /api/v1/auth/login HTTP/1.1");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[1].body).unwrap()["password"],
        "secret"
    );
    assert_eq!(requests[2].line, "GET /api/v1/system/status HTTP/1.1");
    assert_eq!(
        requests[3].line,
        "POST /api/v1/manager/app/app/remove HTTP/1.1"
    );
    assert_eq!(
        requests[4].line,
        "POST /api/v1/manager/install?profile=a+b HTTP/1.1"
    );
    assert!(requests[4]
        .headers
        .to_ascii_lowercase()
        .contains("cookie: session=test"));
    assert_eq!(requests[4].body, fs::read(package).unwrap());
    assert_eq!(
        requests[5].line,
        "GET /api/v1/manager/app/runtime-app/logs?since_unit_start=true HTTP/1.1"
    );
    assert!(serde_json::from_slice::<serde_json::Value>(&output.stdout).is_ok());
}

#[test]
fn deploy_stops_when_removal_fails() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("500 Internal Server Error", "removal failed"),
    ]);
    let out = cli(d.path())
        .args(["app", "deploy", "app", "--box", &url, "--remove"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("removal failed"));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn setup_sends_password() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let package = d.path().join("packages/x86_64-linux/app.tpk");
    let (url, server) = serve(vec![
        ("200 OK", r#"{"needs_setup":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "hello world"),
    ]);
    success(
        &cli(d.path())
            .env("TEKA_PASSWORD", "secret")
            .args(["app", "deploy", "app", "--box", &url])
            .output()
            .unwrap(),
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[1].line, "POST /api/v1/auth/setup HTTP/1.1");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[1].body).unwrap(),
        serde_json::json!({"password": "secret"})
    );
    assert_eq!(
        requests[3].line,
        "POST /api/v1/manager/install?profile=trusted HTTP/1.1"
    );
    assert_eq!(requests[3].body, fs::read(package).unwrap());
}

#[test]
fn errors_without_password_and_rejects_login_redirect() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let (url, server) = serve(vec![("200 OK", r#"{"enforcement":true}"#)]);
    let out = cli(d.path())
        .args(["app", "deploy", "app", "--box", &url])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("TEKA_PASSWORD"));
    server.join().unwrap();
    let (url, server) = serve(vec![("200 OK", "{}")]);
    let out = cli(d.path())
        .env("TEKA_PASSWORD", "secret")
        .args(["app", "deploy", "app", "--box", &url])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("auth status"));
    server.join().unwrap();
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("302 Found", "login"),
    ]);
    let out = cli(d.path())
        .args(["app", "deploy", "app", "--box", &url])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("302"));
    server.join().unwrap();
}

#[test]
fn apps_flake_environment_and_flag_precedence() {
    let d = TempDir::new().unwrap();
    fs::write(d.path().join("flake.nix"), "{}").unwrap();
    let bin = d.path().join("bin");
    fs::create_dir(&bin).unwrap();
    for name in ["environment#?%", "explicit#?%"] {
        let dir = d.path().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("flake.nix"), "{}").unwrap();
    }
    script(
        &bin.join("nix"),
        "if [ \"$2\" = --raw ]; then printf x86_64-linux; else printf '%s' \"$2\" > \"$TEKA_TEST_NIX_ARGS\"; printf '{\"hello-world\":null}'; fi",
    );
    let captured = d.path().join("nix-args");
    for explicit in [false, true] {
        let mut command = cli(d.path());
        command
            .env("TEKA_APPS_FLAKE_ROOT", d.path().join("environment#?%"))
            .env("TEKA_TEST_NIX_ARGS", &captured)
            .args(["app", "list"]);
        if explicit {
            command.arg("--flake").arg(d.path().join("explicit#?%"));
        }
        let output = command.output().unwrap();
        success(&output);
        assert_eq!(output.stdout, b"hello-world\n");
        let selected = if explicit { "explicit" } else { "environment" };
        assert_eq!(
            fs::read_to_string(&captured).unwrap(),
            format!(
                "path:{}/{selected}%23%3F%25#.",
                d.path().canonicalize().unwrap().display()
            )
        );
    }
}

#[test]
fn app_discovery_selects_the_nearest_registry() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    apps_flake(&root);
    discovery_flake(&root, r#"{"parent":null}"#);
    let local = root.join("local");
    let unrelated = local.join("unrelated");
    discovery_flake(&unrelated, "null");
    let nested = unrelated.join("nested");
    fs::create_dir(&nested).unwrap();
    for (names, expected, parent) in [
        (r#"{"local":null}"#, "local\n", false),
        ("{}", "", false),
        ("null", "parent\n", true),
    ] {
        discovery_flake(&local, names);
        let (output, probes) = discover(&root, &nested, &[]);
        success(&output);
        assert_eq!(output.stdout, expected.as_bytes());
        let mut expected_probes = format!(
            "{root}#.\n{unrelated}#.\n{root}#.\n{local}#.\n",
            root = root.display(),
            unrelated = unrelated.display(),
            local = local.display(),
        );
        if parent {
            expected_probes.push_str(&format!("{}#.\n", root.display()));
        }
        assert_eq!(probes, expected_probes);
    }
    discovery_flake(&local, r#"{"local":null}"#);
    let (output, probes) = discover(&root, &local, &[]);
    success(&output);
    assert_eq!(output.stdout, b"local\n");
    assert_eq!(
        probes,
        format!("{}#.\n{}#.\n", root.display(), local.display())
    );
}

#[test]
fn app_discovery_stops_at_git_roots_without_searching_children() {
    for worktree in [false, true] {
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        apps_flake(&root);
        discovery_flake(&root, r#"{"outside":null}"#);
        let repo = root.join("repo");
        discovery_flake(&repo, "null");
        discovery_flake(&repo.join("apps"), r#"{"child":null}"#);
        if worktree {
            fs::write(repo.join(".git"), "gitdir: /unused\n").unwrap();
        } else {
            fs::create_dir(repo.join(".git")).unwrap();
        }
        let (output, probes) = discover(&root, &repo, &[]);
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("no flake exporting teka.apps"));
        assert_eq!(probes, format!("{}#.\n", repo.display()));
    }
}

#[test]
fn app_discovery_reports_evaluation_errors_without_falling_back() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    apps_flake(&root);
    discovery_flake(&root, r#"{"parent":null}"#);
    let local = root.join("local");
    discovery_flake(&local, "null");
    fs::write(local.join("eval-error"), "broken local flake\n").unwrap();
    let (output, probes) = discover(&root, &local, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("broken local flake"));
    assert_eq!(
        probes,
        format!("{}#.\n{}#.\n", root.display(), local.display())
    );
}

#[test]
fn explicit_flakes_must_export_the_app_registry() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    apps_flake(&root);
    discovery_flake(&root, r#"{"parent":null}"#);
    let local = root.join("local");
    discovery_flake(&local, "null");
    let (output, probes) = discover(&root, &local, &["--flake", "."]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no teka.apps output"));
    assert_eq!(probes, format!("{}#.\n", local.display()));
}

fn discovery_flake(directory: &Path, names: &str) {
    fs::create_dir_all(directory).unwrap();
    fs::write(directory.join("flake.nix"), "{}").unwrap();
    fs::write(directory.join("app-paths.json"), names).unwrap();
}

fn discover(root: &Path, cwd: &Path, args: &[&str]) -> (Output, String) {
    let probes = root.join("probes");
    fs::write(&probes, "").unwrap();
    script(
        &root.join("bin/nix"),
        r#"flake=${2%#.}
case "$flake" in
    git+file://*)
        dir=${flake##*\?dir=}
        dir=$(printf '%s' "$dir" | sed 's/%2F/\//g')
        flake=${flake#git+file://}
        flake=${flake%\?dir=*}
        if [ -n "$dir" ]; then flake=$flake/$dir; fi
        ;;
    path:*) flake=${flake#path:} ;;
esac
printf '%s#.\n' "$flake" >> "$TEKA_TEST_PROBES"
if [ -f "$flake/eval-error" ]; then
    cat "$flake/eval-error" >&2
    exit 1
fi
cat "$flake/app-paths.json""#,
    );
    let output = cli(root)
        .current_dir(cwd)
        .env("TEKA_TEST_PROBES", &probes)
        .args(["app", "list"])
        .args(args)
        .output()
        .unwrap();
    (output, fs::read_to_string(probes).unwrap())
}

#[test]
fn initialized_apps_build_without_names_or_flake_flags() {
    for enclosing_repository in [false, true] {
        let d = TempDir::new().unwrap();
        apps_flake(d.path());
        fs::create_dir(d.path().join("example-source")).unwrap();
        fs::write(d.path().join("example-source/package.nix"), "{}").unwrap();
        fs::write(d.path().join("example-source/flake.nix"), "{}").unwrap();
        script(
            &d.path().join("bin/nix"),
            &NIX_MOCK.replace(
                r#"{"app":null,"hello-world":null}"#,
                r#"{"hello-world":null}"#,
            ),
        );
        fs::write(d.path().join("flake.nix"), "{}").unwrap();
        if enclosing_repository {
            let output = Command::new("git")
                .arg("-C")
                .arg(d.path())
                .arg("init")
                .output()
                .unwrap();
            success(&output);
        }
        success(
            &cli(d.path())
                .args(["app", "init", "projects with space/hello-world"])
                .output()
                .unwrap(),
        );
        let app = d.path().join("projects with space/hello-world");
        assert_eq!(app.join(".git").exists(), !enclosing_repository);
        let nested = app.join("src/nested");
        fs::create_dir_all(&nested).unwrap();
        for cwd in [&app, &nested] {
            let output = cli(d.path())
                .current_dir(cwd)
                .args(["app", "build"])
                .output()
                .unwrap();
            success(&output);
            assert_eq!(output.stdout, b"result/hello-world/app.tpk\n");
            assert!(cwd.join("result/hello-world/app.tpk").is_file());
            let calls = fs::read_to_string(cwd.join("calls")).unwrap();
            let dir = if enclosing_repository {
                "projects%20with%20space%2Fhello-world"
            } else {
                ""
            };
            assert!(calls.contains(&format!("?dir={dir}\n")), "{calls}");
        }
    }
}

#[test]
fn build_selects_the_deepest_app_directory_in_a_nested_flake() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let flake = d.path().join("workspace");
    let cwd = flake.join("apps/browser demo/src");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(flake.join("flake.nix"), "{}").unwrap();
    script(
        &d.path().join("bin/nix"),
        &NIX_MOCK.replace(
            r#"{"app":null,"hello-world":null}"#,
            r#"{"app":"apps","hello-world":"apps/browser demo"}"#,
        ),
    );

    for (args, expected) in [
        (&["app", "build"][..], "hello-world"),
        (&["app", "build", "app"][..], "app"),
    ] {
        let output = cli(d.path()).current_dir(&cwd).args(args).output().unwrap();
        success(&output);
        assert_eq!(
            output.stdout,
            format!("result/{expected}/app.tpk\n").as_bytes()
        );
    }
    let calls = fs::read_to_string(cwd.join("calls")).unwrap();
    assert!(calls.contains("?dir=workspace\n"), "{calls}");
}

#[test]
fn build_uses_the_workspace_for_a_registered_template_directory() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let template = d.path().join("examples/hello-world");
    let cwd = template.join("src");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(template.join("flake.nix"), "{}").unwrap();
    script(
        &d.path().join("bin/nix"),
        &NIX_MOCK.replace(
            r#"*) printf '{"app":null,"hello-world":null}' ;;"#,
            r#"*dir=examples%2Fhello-world#.*) echo 'template SDK unavailable' >&2; exit 1 ;;
        *) printf '{"app":null,"hello-world":"examples/hello-world"}' ;;"#,
        ),
    );
    let listing = cli(d.path())
        .current_dir(&cwd)
        .args(["app", "list"])
        .output()
        .unwrap();
    success(&listing);
    assert_eq!(listing.stdout, b"app\nhello-world\n");

    let output = cli(d.path())
        .current_dir(&cwd)
        .args(["app", "build"])
        .output()
        .unwrap();
    success(&output);
    assert_eq!(output.stdout, b"result/hello-world/app.tpk\n");
    assert!(fs::read_to_string(cwd.join("calls"))
        .unwrap()
        .contains("?dir=\n"));

    let output = cli(d.path())
        .current_dir(&cwd)
        .args(["app", "build", "--flake", ".."])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("template SDK unavailable"));
}

#[test]
fn app_discovery_reports_invalid_workspace_registry() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let nested = d.path().join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("flake.nix"), "{}").unwrap();
    script(
        &d.path().join("bin/nix"),
        r#"case "$2" in
    *'dir=#.') echo 'invalid workspace registry' >&2; exit 1 ;;
    *) printf '%s' '{"nested":"."}' ;;
esac"#,
    );

    let list = || {
        let mut cmd = cli(d.path());
        cmd.current_dir(&nested).args(["app", "list"]);
        cmd
    };
    let implicit = list().output().unwrap();
    assert!(!implicit.status.success());
    assert!(String::from_utf8_lossy(&implicit.stderr).contains("invalid workspace registry"));

    let explicit = list().args(["--flake", "."]).output().unwrap();
    success(&explicit);
    assert_eq!(explicit.stdout, b"nested\n");
}

#[test]
fn build_and_deploy_reject_ambiguous_or_invalid_discovered_apps() {
    for command in ["build", "deploy"] {
        for (names, reason) in [
            ("{}", "no apps declared in teka.apps"),
            (r#"{"bad.name":null}"#, "invalid app id 'bad.name'"),
            (
                r#"{"app":null,"hello-world":null}"#,
                "specify an app explicitly",
            ),
            (
                r#"{"app":".","hello-world":"."}"#,
                "specify an app explicitly",
            ),
        ] {
            let d = TempDir::new().unwrap();
            apps_flake(d.path());
            script(
                &d.path().join("bin/nix"),
                &NIX_MOCK.replace(r#"{"app":null,"hello-world":null}"#, names),
            );
            let mut process = cli(d.path());
            process.args(["app", command]);
            if command == "deploy" {
                process.args(["--box", "http://127.0.0.1:1"]);
            }
            let output = process.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains(reason), "{stderr}");
            assert!(!d.path().join("calls").exists());
            assert!(!d.path().join("result").exists());
        }
    }
}

#[test]
fn deploy_defaults_to_the_only_declared_app() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    script(
        &d.path().join("bin/nix"),
        &NIX_MOCK.replace(
            r#"{"app":null,"hello-world":null}"#,
            r#"{"hello-world":null}"#,
        ),
    );
    let outside = TempDir::new().unwrap();
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"hello-world"}"#),
        ("200 OK", "hello world"),
    ]);
    success(
        &cli(d.path())
            .current_dir(outside.path())
            .args(["app", "deploy", "--box", &url, "--flake"])
            .arg(d.path())
            .output()
            .unwrap(),
    );
    assert_eq!(
        server.join().unwrap()[2].body,
        fs::read(d.path().join("packages/x86_64-linux/hello-world.tpk")).unwrap()
    );
    assert!(outside.path().join("calls").is_file());
    assert!(!outside.path().join("result").exists());
}

#[test]
fn build_prints_paths_and_lists_apps_without_a_device() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    for target in [&["--arch", "aarch64"][..], &[], &["--arch", "x86_64"]] {
        let out = cli(d.path())
            .env("TEKA_BOX", "not-a-host-url")
            .args(["app", "build", "hello-world"])
            .args(target)
            .output()
            .unwrap();
        success(&out);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            "result/hello-world/app.tpk"
        );
    }
    let mut file = fs::File::open(d.path().join("result/hello-world/app.tpk")).unwrap();
    let package = teka::tpk::read(&mut file).unwrap();
    teka::tpk::verify(&mut file, &package).unwrap();
    assert_eq!(package.manifest.components[0].id, "hello-world");
    let calls = fs::read_to_string(d.path().join("calls")).unwrap();
    assert!(calls.contains("appIds\n[\"hello-world\"]\n"));
    assert!(calls.contains("targetSystems\n[\"aarch64-linux\"]\n"));
    assert!(calls.contains("targetSystems\n[\"x86_64-linux\"]\n"));
    assert!(calls.contains("?dir=\n"));
    assert!(calls.contains("--file"));
    assert!(calls.contains("--out-link"));
    assert!(!calls.contains("#packages"));
    let out = cli(d.path()).args(["app", "list"]).output().unwrap();
    success(&out);
    assert_eq!(out.stdout, b"app\nhello-world\n");
}

#[test]
fn deploy_installs_a_copied_build_without_nix_or_a_project() {
    let project = TempDir::new().unwrap();
    apps_flake(project.path());
    let build = cli(project.path())
        .args(["app", "build", "hello-world", "app"])
        .output()
        .unwrap();
    success(&build);
    let stdout = String::from_utf8(build.stdout).unwrap();
    let paths: Vec<_> = stdout.lines().collect();
    assert_eq!(paths, ["result/hello-world/app.tpk", "result/app/app.tpk"]);

    let outside = TempDir::new().unwrap();
    let names = ["./hello-world.tpk", "app.tpk"];
    for (path, name) in paths.into_iter().zip(names) {
        fs::copy(project.path().join(path), outside.path().join(name)).unwrap();
    }
    drop(project);

    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"aarch64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"hello-world"}"#),
        ("200 OK", "healthy"),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
    ]);
    success(
        &cli(outside.path())
            .env("PATH", outside.path())
            .args(["app", "deploy", "--box", &url])
            .args(names)
            .output()
            .unwrap(),
    );
    let requests = server.join().unwrap();
    for (index, name) in [2, 4].into_iter().zip(names) {
        assert_eq!(
            requests[index].body,
            fs::read(outside.path().join(name)).unwrap()
        );
    }
}

#[test]
fn build_passes_builder_and_target_systems() {
    for (builder, arch) in [
        ("x86_64-linux", "x86_64"),
        ("x86_64-linux", "aarch64"),
        ("aarch64-linux", "x86_64"),
        ("aarch64-linux", "aarch64"),
        ("aarch64-darwin", "x86_64"),
        ("aarch64-darwin", "aarch64"),
    ] {
        let d = TempDir::new().unwrap();
        apps_flake(d.path());
        success(
            &cli(d.path())
                .env("MOCK_SYSTEM", builder)
                .args(["app", "build", "app", "--arch", arch])
                .output()
                .unwrap(),
        );
        let target = format!("{arch}-linux");
        let calls = fs::read_to_string(d.path().join("calls")).unwrap();
        assert!(calls.contains(&format!("builder\n{builder}\n")), "{calls}");
        assert!(
            calls.contains(&format!("targetSystems\n[\"{target}\"]\n")),
            "{calls}"
        );
    }
}

#[test]
fn app_list_shows_nix_progress_before_eval_finishes() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    script(
        &d.path().join("bin/nix"),
        r#"echo 'copying flake input' >&2
for attempt in 1 2 3 4 5; do
    if [ -f progress-seen ]; then
        printf '{"hello-world":null}'
        exit 0
    fi
    sleep 1
done
echo 'progress was never received' >&2
exit 1"#,
    );
    let mut child = cli(d.path())
        .args(["app", "list"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut progress = String::new();
    stderr.read_line(&mut progress).unwrap();
    fs::write(d.path().join("progress-seen"), "").unwrap();
    let mut remaining = String::new();
    stderr.read_to_string(&mut remaining).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{remaining}");
    assert_eq!(progress, "copying flake input\n");
    assert!(remaining.is_empty(), "{remaining}");
    assert_eq!(output.stdout, b"hello-world\n");
}

#[test]
fn list_examples_hides_only_the_default_alias() {
    for examples in ["[\"default\",\"hello-world\"]", "[\"default\"]", "[]"] {
        let d = TempDir::new().unwrap();
        apps_flake(d.path());
        script(
            &d.path().join("bin/nix"),
            &format!(
                r#"case "$*" in
    *metadata*) printf '%s' '{{"revision":"abc","url":"github:ouster-lidar/teka-sdk/abc"}}' ;;
    *flake.templates*) printf '%s' '{{"names":{examples},"is_sdk":false}}' ;;
    *) printf '%s' '{{"app":null,"hello-world":null}}' ;;
esac"#
            ),
        );
        let output = cli(d.path())
            .args(["app", "list", "--examples"])
            .output()
            .unwrap();
        success(&output);
        assert_eq!(
            output.stdout,
            if examples.contains("hello-world") {
                &b"hello-world\n"[..]
            } else {
                &b""[..]
            }
        );
        let output = cli(d.path()).args(["app", "list"]).output().unwrap();
        success(&output);
        assert_eq!(output.stdout, b"app\nhello-world\n");
        assert!(!d.path().join("calls").exists());
    }
}

#[test]
fn build_rejects_apps_missing_from_teka_apps() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let out = cli(d.path())
        .args(["app", "build", "nope"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("unknown app 'nope'"), "{stderr}");
    assert!(!d.path().join("calls").exists());
}

#[test]
fn build_reports_nix_stderr() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    script(
        &d.path().join("bin/nix"),
        r#"if [ "$2" = --raw ]; then
    printf x86_64-linux
elif [ "$1" = build ]; then
    cat >/dev/null
    echo "boom-from-nix" >&2
    exit 1
else
    printf '{"hello-world":null}'
fi"#,
    );
    let out = cli(d.path())
        .args(["app", "build", "hello-world"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("command failed: boom-from-nix"), "{stderr}");
}

#[test]
fn tpk_inspect_lists_manifest_without_verifying() {
    let d = TempDir::new().unwrap();
    let path = os_package(d.path(), "os.tpk", Architecture::X86_64);
    let original = fs::read(&path).unwrap();
    let package = teka::tpk::read(&mut std::io::Cursor::new(&original)).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&package.manifest_bytes).unwrap();
    let out = cli(d.path())
        .args(["tpk", "inspect"])
        .arg(&path)
        .output()
        .unwrap();
    success(&out);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.starts_with("Manifest\n  device test (OS, x86_64)\n  root ")
            && text.contains("- os.efi")
            && text.contains("zstd")
            && !text.contains("Verification")
            && !text.contains('✓'),
        "{text}"
    );
    let inspect_json = || {
        let out = cli(d.path())
            .args(["tpk", "inspect", "--json"])
            .arg(&path)
            .output()
            .unwrap();
        success(&out);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
            serde_json::json!({"manifest": manifest})
        );
    };
    inspect_json();
    let mut changed_signature = original.clone();
    changed_signature[16 + package.signature.len() - 1] ^= 1;
    let mut changed_payload = original;
    *changed_payload.last_mut().unwrap() ^= 1;
    for (bytes, error) in [
        (changed_signature, "authenticate envelope"),
        (changed_payload, "HashMismatch"),
    ] {
        fs::write(&path, bytes).unwrap();
        inspect_json();
        let rejected = cli(d.path())
            .args(["tpk", "inspect", "--json", "--verify"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(rejected.status.code(), Some(1));
        assert!(rejected.stdout.is_empty());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains(error));
    }
}

#[test]
fn tpk_inspect_preserves_raw_json_and_bounds_manifest() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("diagnostic.tpk");
    let manifest = serde_json::json!({
        "format": 99, "arch": null, "bao_root": null,
        "components": [{"type": "future", "version": null, "custom": {"nullable": null}}],
        "diagnostic": [1, null, "unknown"]
    });
    let json = serde_json::to_vec(&manifest).unwrap();
    let cms = openssl::pkcs7::Pkcs7::sign(
        common::signing(false).1,
        common::signing(false).0,
        &openssl::stack::Stack::new().unwrap(),
        &json,
        openssl::pkcs7::Pkcs7Flags::NOATTR | openssl::pkcs7::Pkcs7Flags::BINARY,
    )
    .unwrap()
    .to_der()
    .unwrap();
    let mut bytes = teka::tpk::MAGIC.to_vec();
    bytes.extend((cms.len() as u32).to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(&cms);
    fs::write(&path, &bytes).unwrap();
    let inspect = |json: bool| {
        let mut command = cli(d.path());
        command.args(["tpk", "inspect"]).arg(&path);
        if json {
            command.arg("--json");
        }
        command.output().unwrap()
    };
    let out = inspect(true);
    success(&out);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        serde_json::json!({"manifest": manifest})
    );
    let text = inspect(false);
    assert_eq!(text.status.code(), Some(1));
    assert!(text.stdout.is_empty());
    let mut invalid = vec![bytes[..15].to_vec(), bytes[..bytes.len() - 1].to_vec()];
    let mut bad_magic = bytes.clone();
    bad_magic[0] ^= 1;
    invalid.push(bad_magic);
    for (offset, size) in [(8, 0), (8, teka::tpk::MAX_SIGNATURE as u32 + 1), (12, 1)] {
        let mut changed = bytes.clone();
        changed[offset..offset + 4].copy_from_slice(&size.to_le_bytes());
        invalid.push(changed);
    }
    for bytes in invalid {
        fs::write(&path, bytes).unwrap();
        let out = inspect(true);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn tpk_stream_rejects_corruption_in_selected_archive_group_before_output() {
    let directory = TempDir::new().unwrap();
    let package = app_package(
        directory.path(),
        "apps.tpk",
        Architecture::X86_64,
        &["app", "other"],
    );
    fs::write(
        directory.path().join("apps.pem"),
        common::signing(false).1.to_pem().unwrap(),
    )
    .unwrap();
    let stream = || {
        cli(directory.path())
            .args(["tpk", "stream"])
            .arg(&package)
            .arg("--trust")
            .arg(directory.path())
            .args(["--member", "app.raw", "--offset", "23", "--size", "101"])
            .output()
            .unwrap()
    };
    let valid = stream();
    success(&valid);
    assert_eq!(valid.stdout, b"test app image".repeat(256)[23..124]);
    corrupt_package(&package, 1);
    let rejected = stream();
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("HashMismatch"));
}

#[test]
fn cli_rejects_invalid_usage() {
    let d = TempDir::new().unwrap();
    for args in [
        vec!["box", "select", "http://user:SENSITIVE@box"],
        vec!["box", "discover"],
        vec!["box", "connect"],
        vec!["box", "disconnect"],
        vec!["box", "list", "--timeout", "1"],
        vec!["box", "status", "box", "--box", "http://box/"],
        vec!["app", "deploy", "--host", "device.local", "app"],
        vec!["app", "deploy", "-H", "device.local", "app"],
        vec!["system", "status", "--host", "device.local"],
        vec!["system", "status", "-H", "device.local"],
        vec!["app", "deploy"],
        vec![
            "app",
            "deploy",
            "--box",
            "http://device",
            "--build",
            "hello-world",
        ],
        vec![
            "app",
            "deploy",
            "--box",
            "http://device",
            "--jobs",
            "0",
            "app",
        ],
        vec!["app", "build", "hello-world", "--arch", "unknown"],
        vec!["tpk", "inspect", "x.tpk", "--trust", "dir"],
    ] {
        let out = cli(d.path()).args(&args).output().unwrap();
        assert!(!String::from_utf8_lossy(&out.stderr).contains("SENSITIVE"));
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn deploy_requires_host() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let out = cli(d.path())
        .args(["app", "deploy", "hello-world"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--box"));
    assert!(!d.path().join("calls").exists());
}

#[test]
fn box_resolution_precedence_and_cardinality() {
    use clap::Parser;
    #[derive(Parser)]
    struct Options {
        #[command(flatten)]
        target: teka_cli::target::BoxOptions,
    }
    if let Ok(flags) = std::env::var("TEKA_TEST_TARGET_FLAGS") {
        let options = Options::parse_from(std::iter::once("test").chain(flags.split_whitespace()));
        let expected: Option<Vec<String>> =
            serde_json::from_str(&std::env::var("TEKA_TEST_TARGET_EXPECTED").unwrap()).unwrap();
        match expected {
            Some(expected) => {
                assert_eq!(options.target.resolve().unwrap(), expected);
                assert_eq!(options.target.required().is_ok(), !expected.is_empty());
                if expected.len() == 1 {
                    assert_eq!(options.target.single().unwrap(), expected[0]);
                } else {
                    assert!(options.target.single().is_err());
                }
            }
            None => {
                assert!(options.target.resolve().is_err());
                assert!(options.target.required().is_err());
                assert!(options.target.single().is_err());
            }
        }
        return;
    }
    let d = TempDir::new().unwrap();
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, r#"{"selected_devices":["http://saved.local/"]}"#).unwrap();
    let check =
        |flags: &str, primary: Option<&str>, legacy: Option<&str>, expected: Option<Vec<&str>>| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "box_resolution_precedence_and_cardinality"])
                .env("XDG_CONFIG_HOME", d.path().join("config"))
                .env_remove("TEKA_BOX")
                .env_remove("TEKA_DEVICE")
                .env("TEKA_TEST_TARGET_FLAGS", flags)
                .env(
                    "TEKA_TEST_TARGET_EXPECTED",
                    serde_json::to_string(&expected).unwrap(),
                );
            if let Some(value) = primary {
                command.env("TEKA_BOX", value);
            }
            if let Some(value) = legacy {
                command.env("TEKA_DEVICE", value);
            }
            success(&command.output().unwrap());
        };
    for (flags, primary, legacy, expected) in [
        (
            "--box primary.local --device invalid?legacy",
            Some("invalid?env"),
            Some("invalid?old"),
            vec!["http://primary.local/"],
        ),
        (
            "--device invalid?legacy --box one.local --box two.local",
            None,
            None,
            vec!["http://one.local/", "http://two.local/"],
        ),
        (
            "--device old.local --device other.local",
            Some("invalid?env"),
            None,
            vec!["http://old.local/", "http://other.local/"],
        ),
        (
            "",
            Some("env.local"),
            Some("invalid?old"),
            vec!["http://env.local/"],
        ),
        ("", None, Some("old-env.local"), vec!["http://saved.local/"]),
        ("--box SAVED", None, None, vec!["http://saved.local/"]),
        ("--box saved.local", None, None, vec!["http://saved.local/"]),
        (
            "--box https://saved.example:8443/base",
            None,
            None,
            vec!["https://saved.example:8443/base/"],
        ),
        (
            "--box 2001:db8::1",
            None,
            None,
            vec!["http://[2001:db8::1]/"],
        ),
        ("--device saved", None, None, vec!["http://saved.local/"]),
        ("", Some("saved"), None, vec!["http://saved.local/"]),
        ("", None, None, vec!["http://saved.local/"]),
    ] {
        check(flags, primary, legacy, Some(expected));
    }
    for value in ["", "invalid?host"] {
        check("", Some(value), None, None);
    }
    fs::write(
        &config,
        r#"{"selected_devices":["http://one.local/","http://two.local/"]}"#,
    )
    .unwrap();
    check(
        "",
        None,
        None,
        Some(vec!["http://one.local/", "http://two.local/"]),
    );
    fs::write(&config, "{}").unwrap();
    check("", None, Some("old-env.local"), Some(vec![]));
}

#[test]
fn box_flags_hide_compatibility_inputs() {
    let d = TempDir::new().unwrap();
    for args in [
        vec!["box", "status", "--help"],
        vec!["app", "deploy", "--help"],
        vec!["system", "status", "--help"],
        vec!["system", "update", "--help"],
    ] {
        let out = cli(d.path()).args(args).output().unwrap();
        success(&out);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("--box <ID_OR_URL>"));
        assert!(!text.contains("--device"));
        assert!(!text.contains("TEKA_DEVICE"));
    }
}

#[test]
fn box_keeps_device_as_a_hidden_alias() {
    let d = TempDir::new().unwrap();
    let help = cli(d.path())
        .env("PATH", "")
        .arg("--help")
        .output()
        .unwrap();
    success(&help);
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.lines().any(|line| line.starts_with("  box ")));
    assert!(!text.lines().any(|line| line.starts_with("  device ")));

    let expected = cli(d.path())
        .args(["box", "list", "--json"])
        .output()
        .unwrap();
    success(&expected);
    let alias = cli(d.path())
        .args(["device", "list", "--json"])
        .output()
        .unwrap();
    success(&alias);
    assert_eq!(alias.stdout, expected.stdout);
    assert_eq!(alias.stderr, expected.stderr);
}

#[test]
fn device_list_retains_connections_without_credentials() {
    let d = TempDir::new().unwrap();
    let list = || {
        cli(d.path())
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("TEKA_BOX", "ignored.local")
            .args(["box", "list"])
            .output()
            .unwrap()
    };
    let out = list();
    success(&out);
    assert!(out.stdout.is_empty());
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, r#"{"selected_devices":["ZULU.local:80"]}"#).unwrap();
    let out = list();
    success(&out);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "* zulu\n");
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"hostname":"localhost"}"#),
        ("200 OK", r#"{"auth_disabled":true}"#),
    ]);
    for _ in 0..2 {
        success(
            &cli(d.path())
                .args(["box", "select", &format!("{url}/base")])
                .output()
                .unwrap(),
        );
    }
    server.join().unwrap();
    let url = format!("{url}/base/");
    let out = list();
    success(&out);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "* localhost\n  zulu\n"
    );
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(saved["boxes"]["localhost"]["url"], url);
    assert_eq!(saved["boxes"]["localhost"]["selected"], true);
    assert_eq!(saved["boxes"]["zulu"]["url"], "http://zulu.local/");
    assert_eq!(saved["boxes"]["zulu"]["selected"], false);
    assert!(saved.get("devices").is_none());
    assert!(saved.get("selected_devices").is_none());

    fs::write(
        &config,
        r#"{"devices":["http://user:secret@box", "ok.local"]}"#,
    )
    .unwrap();
    let out = list();
    success(&out);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "  ok\n");
    let warning = String::from_utf8(out.stderr).unwrap();
    assert!(warning.contains("invalid devices entry"));
    assert!(!warning.contains("secret"));
}

#[cfg(target_os = "linux")]
#[test]
fn box_password_round_trips_through_secret_service() {
    let tools = ["dbus-run-session", "gnome-keyring-daemon"];
    if let Some(missing) = tools.iter().find(|tool| {
        !Command::new("sh")
            .args(["-c", "command -v \"$1\"", "sh", tool])
            .output()
            .is_ok_and(|out| out.status.success())
    }) {
        eprintln!("skipping: {missing} not found");
        return;
    }
    let d = TempDir::new().unwrap();
    let run = d.path().join("run");
    fs::create_dir(&run).unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    // Nix dbus lacks /etc/dbus-1/session.conf; a private config also avoids host activation.
    let bus_config = d.path().join("session.conf");
    fs::write(
        &bus_config,
        format!(
            r#"<busconfig><type>session</type><listen>unix:dir={}</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/>
<allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"#,
            run.display()
        ),
    )
    .unwrap();
    let select = |url: &str, password: Option<&str>, unlock: bool| {
        let teka = cli(d.path());
        let mut c = Command::new("dbus-run-session");
        for (key, value) in teka.get_envs() {
            match value {
                Some(value) => c.env(key, value),
                None => c.env_remove(key),
            };
        }
        if let Some(password) = password {
            c.env("TEKA_PASSWORD", password);
        }
        c.current_dir(d.path())
            .env("HOME", d.path())
            .env("XDG_RUNTIME_DIR", &run)
            .arg(format!("--config-file={}", bus_config.display()))
            .args(["--", "sh", "-c"])
            .arg(format!(
                "{}gnome-keyring-daemon --start --components=secrets >/dev/null && exec \"$@\"",
                if unlock {
                    "printf keyring | gnome-keyring-daemon --daemonize --login >/dev/null && "
                } else {
                    ""
                }
            ))
            .args(["sh", env!("CARGO_BIN_EXE_teka"), "box", "select", url])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let auth = ("200 OK", r#"{"enforcement":true}"#);
    let (url, server) = serve(vec![
        auth,
        ("200 OK", "{}"),
        ("200 OK", r#"{"hostname":"keyring-box"}"#),
        auth,
        ("200 OK", "{}"),
        auth,
    ]);
    success(&select(&url, Some("saved-password"), true));
    success(&select(&url, None, true));
    // Without --login the keyring stays locked; scripts must fail rather than prompt.
    let out = select(&url, None, false);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Rerun this command in a terminal to unlock it"),
        "{stderr}"
    );
    assert!(!stderr.contains("Unlocking"), "{stderr}");
    let requests = server.join().unwrap();
    assert_eq!(requests[4].line, "POST /api/v1/auth/login HTTP/1.1");
    assert!(String::from_utf8_lossy(&requests[4].body).contains("saved-password"));
}

#[test]
fn box_select_prefers_an_exact_saved_id_and_skips_discovery() {
    let d = TempDir::new().unwrap();
    let (url, server) = serve(vec![("200 OK", r#"{"auth_disabled":true}"#)]);
    let endpoint = format!("{url}/base/");
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let initial = serde_json::json!({"boxes": {
        "teka-1234": {"url": endpoint},
        "teka-12345": {"url": "http://127.0.0.1:1/", "selected": true}
    }});
    fs::write(&config, initial.to_string()).unwrap();

    let out = cli(d.path())
        .args(["box", "select", "TEKA-1234"])
        .output()
        .unwrap();
    success(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Selected teka-1234\n");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("Discovering"));
    assert_eq!(
        server.join().unwrap()[0].line,
        "GET /base/api/v1/auth/status HTTP/1.1"
    );
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(config).unwrap()).unwrap();
    assert_eq!(saved["boxes"]["teka-1234"]["selected"], true);
    assert_eq!(saved["boxes"]["teka-12345"]["selected"], false);
}

#[test]
fn explicit_ip_endpoint_keeps_its_box_id_in_status_and_deploy() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let mut replies = vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        (
            "200 OK",
            r#"{"hostname":{"current":"Teka-Offline-Box.local"}}"#,
        ),
    ];
    replies.extend([("200 OK", r#"{"auth_disabled":true}"#); 4]);
    replies.extend([
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
    ]);
    let (url, server) = serve(replies);
    let endpoint = format!("{url}/base/");
    let id = "teka-offline-box";

    let out = cli(d.path())
        .args(["box", "select", &endpoint])
        .output()
        .unwrap();
    success(&out);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Selected teka-offline-box\n"
    );
    let out = cli(d.path())
        .args(["box", "list", id, "--json"])
        .output()
        .unwrap();
    success(&out);
    let listed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed[0]["hostname"], id);
    assert_eq!(listed[0]["url"], endpoint);
    assert_eq!(listed[0]["selected"], true);

    for args in [vec!["--box", id], vec!["--box", &endpoint], vec![id]] {
        let out = cli(d.path())
            .args(["box", "status", "--json"])
            .args(args)
            .env("TEKA_PASSWORD", "unused")
            .output()
            .unwrap();
        success(&out);
        let reports: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reports[id]["url"], endpoint);
        assert_eq!(reports[id]["auth"], "disabled");
    }

    let out = cli(d.path())
        .args(["app", "deploy", "app"])
        .output()
        .unwrap();
    success(&out);
    assert!(String::from_utf8_lossy(&out.stderr).contains("teka-offline-box: deploy succeeded"));
    let requests = server.join().unwrap();
    assert_eq!(requests[1].line, "GET /base/api/v1/system/status HTTP/1.1");
    assert!(requests
        .iter()
        .all(|request| request.line.contains(" /base/api/")));
}

#[test]
fn new_ip_selection_reads_the_hostname_after_login() {
    let d = TempDir::new().unwrap();
    let (url, server) = serve(vec![
        ("200 OK", r#"{"enforcement":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"hostname":"127.0.0.1"}"#),
    ]);
    let out = cli(d.path())
        .env("TEKA_PASSWORD", "test-password")
        .args(["box", "select", &url])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("box status has an invalid hostname"),
        "{stderr}"
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[1].line, "POST /api/v1/auth/login HTTP/1.1");
    assert_eq!(requests[2].line, "GET /api/v1/system/status HTTP/1.1");
    assert!(requests[2]
        .headers
        .to_ascii_lowercase()
        .contains("cookie: session=test"));
    assert!(!d.path().join("config/teka/config.json").exists());
}

#[test]
fn box_config_edits_preserve_unknown_fields_and_bad_records() {
    let d = TempDir::new().unwrap();
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let initial = serde_json::json!({
        "unknown": {"future": true},
        "boxes": {
            "alpha": {"url": "https://alpha.example:8443/base", "future": [1, 2]},
            "broken": {"url": 0, "future": "keep"},
            "192.0.2.8": {"url": "http://192.0.2.8/", "selected": true}
        },
        "devices": ["legacy.local", "192.0.2.7", 42],
        "metadata": {"legacy.local": {"pn": "OS1", "future": 1}}
    });
    fs::write(&config, initial.to_string()).unwrap();

    let (url, server) = serve(vec![("200 OK", r#"{"auth_disabled":true}"#)]);
    let url = url.replace("127.0.0.1", "localhost");
    success(
        &cli(d.path())
            .args(["box", "select", &url])
            .output()
            .unwrap(),
    );
    server.join().unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(saved["unknown"], initial["unknown"]);
    assert_eq!(saved["boxes"]["alpha"], initial["boxes"]["alpha"]);
    assert_eq!(saved["boxes"]["broken"], initial["boxes"]["broken"]);
    assert_eq!(saved["boxes"]["192.0.2.8"], initial["boxes"]["192.0.2.8"]);
    assert_eq!(saved["boxes"]["legacy"]["pn"], "OS1");
    assert_eq!(saved["devices"], serde_json::json!(["192.0.2.7", 42]));
    assert_eq!(saved["metadata"], initial["metadata"]);

    let out = cli(d.path())
        .args(["box", "list", "--json"])
        .output()
        .unwrap();
    success(&out);
    let listed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        listed,
        serde_json::json!([
            {"hostname":"alpha", "url":"https://alpha.example:8443/base/", "selected":false, "pn":null, "sn":null},
            {"hostname":"legacy", "url":"http://legacy.local/", "selected":false, "pn":"OS1", "sn":null},
            {"hostname":"localhost", "url":canonical_url(&url).unwrap(), "selected":true, "pn":null, "sn":null}
        ])
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid box record"));
}

#[test]
fn box_hostname_collisions_require_a_specific_endpoint() {
    let d = TempDir::new().unwrap();
    let first = "http://box.local/";
    let second = "https://box.example:8443/base/";
    for args in [
        vec!["box", "select", first, second],
        vec!["box", "status", first, second],
        vec!["app", "deploy", "--box", first, "--box", second, "app"],
    ] {
        let out = cli(d.path()).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{:?}", out);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("hostname"));
        assert!(stderr.contains(first));
        assert!(stderr.contains(second));
    }

    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        serde_json::json!({"devices":[first, second, "other.local"]}).to_string(),
    )
    .unwrap();
    let out = cli(d.path()).args(["box", "list"]).output().unwrap();
    success(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "  other\n");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(first) && stderr.contains(second));
    let out = cli(d.path())
        .args(["box", "status", "--box", "box"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("conflicting endpoints"));
}

#[test]
fn device_select_without_patterns_requires_a_terminal() {
    let d = TempDir::new().unwrap();
    let out = cli(d.path())
        .env("TEKA_PASSWORD", "unused")
        .args(["box", "select"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("supply PATTERN arguments"));
    assert!(!d.path().join("config/teka/config.json").exists());
}

#[test]
fn selected_devices_are_default_deployment_targets() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let replies = vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
    ];
    let (first_tx, first_rx) = mpsc::channel();
    let (second_tx, second_rx) = mpsc::channel();
    let (first, first_server) = serve_with_hook(replies.clone(), move |index| {
        if index == 0 {
            first_tx.send(()).unwrap();
            second_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("authenticate both devices concurrently");
        }
    });
    let (second, second_server) = serve_with_hook(replies, move |index| {
        if index == 0 {
            second_tx.send(()).unwrap();
            first_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("authenticate both devices concurrently");
        }
    });
    let first = first.replace("127.0.0.1", "localhost");
    let proxy = second;
    let second = "http://other.test";
    let command = || {
        let mut command = cli(d.path());
        command
            .env("http_proxy", &proxy)
            .env("no_proxy", "localhost");
        command
    };
    success(
        &command()
            .env("TEKA_BOX", "ignored.local")
            .env("TEKA_PASSWORD", "shared-password")
            .args(["box", "select", &first, second, &first])
            .output()
            .unwrap(),
    );
    let out = command().args(["box", "list", "--json"]).output().unwrap();
    success(&out);
    let devices: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(devices.as_array().unwrap().len(), 2);
    assert!(devices
        .as_array()
        .unwrap()
        .iter()
        .all(|device| device["selected"] == true));
    let out = command().args(["system", "status"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("specify --box"));
    let config = d.path().join("config/teka/config.json");
    let before = fs::read(&config).unwrap();
    let out = command()
        .env("TEKA_PASSWORD", "status-password")
        .args(["box", "status", "--json"])
        .output()
        .unwrap();
    success(&out);
    let reports: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reports.as_object().unwrap().len(), 2);
    assert!(reports
        .as_object()
        .unwrap()
        .values()
        .all(|report| report["auth"] == "disabled" && report.get("source").is_none()));
    assert_eq!(reports["localhost"]["url"], canonical_url(&first).unwrap());
    assert_eq!(reports["other"]["url"], canonical_url(second).unwrap());
    assert_eq!(fs::read(config).unwrap(), before);
    success(&command().args(["app", "deploy", "app"]).output().unwrap());
    for server in [first_server, second_server] {
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 6);
        assert!(requests[4]
            .line
            .ends_with("/api/v1/manager/install?profile=trusted HTTP/1.1"));
    }
}

#[test]
fn empty_environment_password_prompts_without_attempting_login() {
    let d = TempDir::new().unwrap();
    let (url, server) = serve(vec![("200 OK", r#"{"enforcement":true}"#)]);
    let out = cli(d.path())
        .env("TEKA_PASSWORD", "")
        .args([
            "box",
            "select",
            &format!("{url}/one"),
            "http://other.test/two",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("password prompt requires TTY stdin"));
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].line.starts_with("GET "));
    assert!(!d.path().join("config/teka/config.json").exists());
}

#[test]
fn environment_password_failures_do_not_prompt_or_expose_response_bodies() {
    let d = TempDir::new().unwrap();
    for status in [
        "401 Unauthorized",
        "403 Forbidden",
        "500 Server Error",
        "302 Found",
    ] {
        let (url, server) = serve(vec![
            ("200 OK", r#"{"enforcement":true}"#),
            (status, "SENSITIVE response body"),
        ]);
        let out = cli(d.path())
            .env("TEKA_PASSWORD", "SENSITIVE password")
            .args(["box", "select", &url])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("authenticate 127.0.0.1"));
        assert!(!error.contains("http://"));
        assert!(error.contains(&status[..3]));
        assert!(!error.contains("prompt"));
        assert!(!error.contains("SENSITIVE"));
        assert_eq!(server.join().unwrap().len(), 2);
        assert!(!d.path().join("config/teka/config.json").exists());
    }
}

#[test]
fn failed_batch_selection_preserves_previous_targets() {
    let d = TempDir::new().unwrap();
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let previous = r#"{"selected_devices":["http://localhost:1/"]}"#;
    fs::write(&config, previous).unwrap();
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"hostname":"localhost"}"#),
    ]);
    let out = cli(d.path())
        .env("http_proxy", "http://127.0.0.1:1")
        .env("no_proxy", "127.0.0.1")
        .args(["box", "select", &url, "http://other.test"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    server.join().unwrap();
    let out = cli(d.path())
        .args(["box", "list", "--json"])
        .output()
        .unwrap();
    success(&out);
    let devices: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(devices.as_array().unwrap().len(), 1);
    assert_eq!(devices[0]["url"], "http://localhost:1/");
    assert_eq!(devices[0]["selected"], true);
    assert_eq!(fs::read_to_string(config).unwrap(), previous);
}

#[test]
fn known_device_patterns_work_offline_and_forget_preflights_all_patterns() {
    let d = TempDir::new().unwrap();
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let contents = r#"{"devices":["http://one.local/","http://two.local/"],"selected_devices":["http://one.local/","http://two.local/"],"metadata":{"http://one.local/":{"pn":"OS1","sn":"ABC123"}}}"#;
    fs::write(&config, contents).unwrap();
    let out = cli(d.path())
        .args(["box", "list", "abc123", "--json"])
        .output()
        .unwrap();
    success(&out);
    let devices: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(devices.as_array().unwrap().len(), 1);
    assert_eq!(devices[0]["url"], "http://one.local/");
    let out = cli(d.path())
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .args(["box", "forget", "abc123", "no-such-device"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no devices match"));
    assert_eq!(fs::read_to_string(config).unwrap(), contents);
}

#[test]
fn device_status_matches_multiple_known_devices_and_serial_aliases() {
    let d = TempDir::new().unwrap();
    let (url, server) = serve(vec![("200 OK", r#"{"auth_disabled":true}"#); 4]);
    let local = url.replace("127.0.0.1", "localhost");
    let one = format!("{local}/one/");
    let alias = format!("{local}/alias/");
    let two = "http://other.test/two/";
    let command = || {
        let mut command = cli(d.path());
        command.env("http_proxy", &url).env("no_proxy", "localhost");
        command
    };
    let metadata = BTreeMap::from([
        (
            one.clone(),
            serde_json::json!({"pn":"GTW-ONX2","sn":"SN-A"}),
        ),
        (
            alias.clone(),
            serde_json::json!({"pn":"GTW-ONX2","sn":"SN-A"}),
        ),
        (
            two.to_owned(),
            serde_json::json!({"pn":"GTW-ONA2","sn":"SN-B"}),
        ),
    ]);
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let contents = serde_json::json!({"devices":[one,alias,two],"metadata":metadata}).to_string();
    fs::write(&config, &contents).unwrap();
    let out = command()
        .env("TEKA_PASSWORD", "unused")
        .env("TEKA_BOX", "invalid?environment")
        .args(["box", "status", "sn-a", "GTW-ONA", "--json"])
        .output()
        .unwrap();
    success(&out);
    let reports: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reports.len(), 2);
    assert!(reports.values().all(|report| report["auth"] == "disabled"
        && report.get("source").is_none()
        && report.get("device").is_none()));
    assert_eq!(reports["localhost"]["url"], alias);
    assert_eq!(reports["other"]["url"], two);
    let out = command()
        .env("TEKA_PASSWORD", "unused")
        .args(["box", "status", "gtw-on"])
        .output()
        .unwrap();
    success(&out);
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.matches("ID: ").count(), 2);
    assert!(!text.contains("Source: "));
    assert_eq!(text.matches("\n\nID: ").count(), 2);
    assert_eq!(server.join().unwrap().len(), 4);
    let out = command()
        .args(["box", "status", "sn-a", "missing"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no devices match"));
    assert_eq!(fs::read_to_string(config).unwrap(), contents);
}

#[test]
fn box_status_identifies_the_selection_source() {
    let d = TempDir::new().unwrap();
    let (url, server) = serve(vec![("200 OK", r#"{"auth_disabled":true}"#); 5]);
    let url = url.replace("127.0.0.1", "localhost");
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        serde_json::json!({"selected_devices": [format!("{url}/")]}).to_string(),
    )
    .unwrap();
    for (flags, primary, legacy, source) in [
        (
            vec!["--box", &url, "--device", "ignored.local"],
            Some("ignored.local"),
            Some("ignored.local"),
            "--box",
        ),
        (
            vec!["--device", &url],
            Some("ignored.local"),
            Some("ignored.local"),
            "--device",
        ),
        (
            vec![],
            Some(url.as_str()),
            Some("ignored.local"),
            "TEKA_BOX",
        ),
        (
            vec![],
            None,
            Some("ignored.local"),
            "saved selection (teka box select)",
        ),
        (vec![], None, None, "saved selection (teka box select)"),
    ] {
        let mut command = cli(d.path());
        command
            .env("TEKA_PASSWORD", "unused")
            .args(["box", "status"])
            .args(flags);
        if let Some(value) = primary {
            command.env("TEKA_BOX", value);
        }
        if let Some(value) = legacy {
            command.env("TEKA_DEVICE", value);
        }
        let out = command.output().unwrap();
        success(&out);
        assert!(String::from_utf8_lossy(&out.stdout)
            .contains("\nCredentials: env\nDNS: ok\nReachable: true\nAuth: disabled\nIPv4: "));
        assert!(String::from_utf8_lossy(&out.stdout).starts_with(&format!(
            "Device list: {source}\n\nID: localhost\nURL: {url}/\n"
        )));
    }
    assert_eq!(server.join().unwrap().len(), 5);
}

#[test]
fn device_status_json_is_keyed_by_hostname() {
    let d = TempDir::new().unwrap();
    let out = cli(d.path())
        .args(["box", "status", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let (url, server) = serve(vec![("200 OK", r#"{"auth_disabled":true}"#); 3]);
    for args in [
        vec!["box", "status", "--box", &url, "--json"],
        vec!["box", "status", &url, "--json"],
    ] {
        let out = cli(d.path())
            .env("TEKA_PASSWORD", "unused")
            .env("TEKA_BOX", "invalid?environment")
            .args(args)
            .output()
            .unwrap();
        success(&out);
        let reports: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reports.len(), 1);
        let report = &reports["127.0.0.1"];
        assert_eq!(report["url"], canonical_url(&url).unwrap());
        assert!(report.get("device").is_none());
        assert!(report.get("source").is_none());
    }
    let out = cli(d.path())
        .env("TEKA_PASSWORD", "unused")
        .args(["box", "status", &url])
        .output()
        .unwrap();
    success(&out);
    assert!(String::from_utf8_lossy(&out.stdout).starts_with(&format!(
        "Device list: arguments\n\nID: 127.0.0.1\nURL: {url}/\n"
    )));
    assert_eq!(server.join().unwrap().len(), 3);
    assert!(!d.path().join("config/teka/config.json").exists());
}

#[test]
fn device_status_logs_out_and_never_sets_up() {
    for (http_status, auth, expected) in [
        ("200 OK", r#"{"enforcement":true}"#, "ok"),
        ("200 OK", r#"{"needs_setup":true}"#, "unverified"),
        ("302 Found", r#"{"enforcement":true}"#, "unverified"),
        ("401 Unauthorized", r#"{"enforcement":true}"#, "unverified"),
        ("200 OK", "invalid json", "unverified"),
    ] {
        let d = TempDir::new().unwrap();
        let mut replies = vec![(http_status, auth)];
        if expected == "ok" {
            replies.extend([("200 OK", "{}"), ("200 OK", "{}")]);
        }
        let (url, server) = serve(replies);
        let out = cli(d.path())
            .env("TEKA_PASSWORD", "status-secret")
            .env("TEKA_BOX", &url)
            .args(["box", "status", "--json"])
            .output()
            .unwrap();
        success(&out);
        let mut reports: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reports.len(), 1);
        let mut report = reports.remove("127.0.0.1").unwrap();
        let reverse = report["ipv4"][0].get_mut("reverse").unwrap();
        assert!(reverse.is_null() || reverse.is_string());
        *reverse = serde_json::Value::Null;
        assert_eq!(
            report,
            serde_json::json!({
                "url": canonical_url(&url).unwrap(),
                "credentials": "env",
                "reachable": true, "auth": expected, "dns": "ok",
                "ipv4": [{"address": "127.0.0.1", "reverse": null}], "ipv6": [],
            })
        );
        let requests = server.join().unwrap();
        assert!(requests
            .iter()
            .all(|request| !request.line.contains("/auth/setup")));
        if expected == "ok" {
            assert_eq!(requests[1].line, "POST /api/v1/auth/login HTTP/1.1");
            assert_eq!(requests[2].line, "POST /api/v1/auth/logout HTTP/1.1");
            assert!(requests[2]
                .headers
                .to_ascii_lowercase()
                .contains("cookie: session=test"));
        }
        assert!(!d.path().join("config").exists());
    }
}

#[test]
fn arch_accepts_aliases() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    for arch in ["arm64", "amd64"] {
        success(
            &cli(d.path())
                .args(["app", "build", "hello-world", "--arch", arch])
                .output()
                .unwrap(),
        );
    }
    let calls = fs::read_to_string(d.path().join("calls")).unwrap();
    assert!(calls.contains("targetSystems\n[\"aarch64-linux\"]\n"));
    assert!(calls.contains("targetSystems\n[\"x86_64-linux\"]\n"));
}

#[test]
fn host_flag_overrides_environment() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"hello-world"}"#),
        ("200 OK", "hello world"),
    ]);
    success(
        &cli(d.path())
            .env("TEKA_BOX", "http://127.0.0.1:1")
            .args(["app", "deploy", "hello-world", "--box", &url])
            .output()
            .unwrap(),
    );
    server.join().unwrap();
}

#[test]
fn deploy_builds_unique_architectures_once_and_preserves_standalone_build() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    success(
        &cli(d.path())
            .args(["app", "build", "app"])
            .output()
            .unwrap(),
    );
    let standalone = d.path().join("result/app/app.tpk");
    corrupt_package(&standalone, 0);
    let stale = fs::read(&standalone).unwrap();
    fs::remove_file(d.path().join("calls")).unwrap();

    let arm_replies = vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"arm64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
        ("200 OK", r#"{"success":true,"app_id":"hello-world"}"#),
        ("200 OK", "healthy"),
    ];
    let x86_replies = vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
        ("200 OK", r#"{"success":true,"app_id":"hello-world"}"#),
        ("200 OK", "healthy"),
    ];
    let (arm_tx, arm_rx) = mpsc::channel();
    let (x86_tx, x86_rx) = mpsc::channel();
    let (arm_url, arm_server) = serve_with_hook(arm_replies, move |index| {
        if index == 2 {
            arm_tx.send(()).unwrap();
            x86_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("x86 install must start before arm install finishes");
        }
    });
    let (x86_url, x86_server) = serve_with_hook(x86_replies, move |index| {
        if index == 2 {
            x86_tx.send(()).unwrap();
            arm_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("arm install must start before x86 install finishes");
        }
    });
    let x86_url = x86_url.replace("127.0.0.1", "localhost");
    let out = cli(d.path())
        .args([
            "app",
            "deploy",
            "--jobs",
            "2",
            "--box",
            &arm_url,
            "--box",
            &x86_url,
            "app",
            "hello-world",
        ])
        .output()
        .unwrap();
    success(&out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let store = d.path().join("packages/teka-multi").canonicalize().unwrap();
    let arm_requests = arm_server.join().unwrap();
    let x86_requests = x86_server.join().unwrap();
    let install_bodies = |requests: &[Request]| {
        requests
            .iter()
            .filter(|request| request.line.starts_with("POST /api/v1/manager/install"))
            .map(|request| request.body.clone())
            .collect::<Vec<_>>()
    };
    for (target, requests) in [
        ("aarch64-linux", &arm_requests),
        ("x86_64-linux", &x86_requests),
    ] {
        let expected = ["app", "hello-world"].map(|app| {
            fs::read(
                d.path()
                    .join("packages")
                    .join(target)
                    .join(format!("{app}.tpk")),
            )
            .unwrap()
        });
        assert_eq!(install_bodies(requests), expected);
        let package = store.join(target).join("app/app.tpk");
        assert!(
            stderr.contains(&format!("teka: installing {} (", package.display())),
            "{stderr}"
        );
    }
    assert_eq!(fs::read(standalone).unwrap(), stale);
    let calls = fs::read_to_string(d.path().join("calls")).unwrap();
    assert_eq!(calls.lines().filter(|line| *line == "build").count(), 1);
    assert!(calls.contains("appIds\n[\"app\",\"hello-world\"]\n"));
    assert!(calls.contains("targetSystems\n[\"aarch64-linux\",\"x86_64-linux\"]\n"));
    let (_, args) = calls.split_once("--out-link\n").unwrap();
    let out_link = Path::new(args.lines().next().unwrap());
    assert!(out_link.is_absolute());
    assert!(!out_link.parent().unwrap().exists());
}

#[test]
fn deploy_reuses_one_build_for_same_architecture_hosts() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let (first_url, first_server) = serve(vec![
        ("200 OK", r#"{"enforcement":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"architecture":"arm64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
    ]);
    let (second_url, second_server) = serve(vec![
        ("200 OK", r#"{"enforcement":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"architecture":"aarch64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
    ]);
    let second_url = second_url.replace("127.0.0.1", "localhost");
    let out = cli(d.path())
        .env("TEKA_PASSWORD", "secret")
        .args([
            "app",
            "deploy",
            "--box",
            &first_url,
            "--box",
            &second_url,
            "app",
        ])
        .output()
        .unwrap();
    success(&out);
    for requests in [first_server.join().unwrap(), second_server.join().unwrap()] {
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[1].line, "POST /api/v1/auth/login HTTP/1.1");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&requests[1].body).unwrap()["password"],
            "secret",
        );
    }
    let calls = fs::read_to_string(d.path().join("calls")).unwrap();
    assert_eq!(calls.lines().filter(|line| *line == "build").count(), 1);
    assert!(calls.contains("targetSystems\n[\"aarch64-linux\"]\n"));
    assert!(!d.path().join("packages/teka-multi").exists());
    assert!(!d.path().join("result").exists());
}

#[test]
fn deploy_rejects_a_package_for_the_wrong_architecture_on_any_box() {
    let d = TempDir::new().unwrap();
    let package = app_package(d.path(), "app.tpk", Architecture::Aarch64, &["app"]);
    let (arm_url, arm_server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"aarch64"}"#),
    ]);
    let (x86_url, x86_server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"x86_64"}"#),
    ]);
    let x86_url = x86_url.replace("127.0.0.1", "localhost");
    let out = cli(d.path())
        .args(["app", "deploy", "--box", &arm_url, "--box", &x86_url])
        .arg(package)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("is for aarch64; device is x86_64"),
        "{stderr}"
    );
    assert_eq!(arm_server.join().unwrap().len(), 2);
    assert_eq!(x86_server.join().unwrap().len(), 2);
}

#[test]
fn deploy_rejects_invalid_files_before_contacting_device() {
    let d = TempDir::new().unwrap();
    let valid = app_package(d.path(), "valid.tpk", Architecture::Aarch64, &["app"]);
    let raw = d.path().join("app.raw");
    fs::write(&raw, fs::read(&valid).unwrap()).unwrap();
    let malformed = d.path().join("malformed.tpk");
    fs::write(&malformed, b"not an archive").unwrap();
    let corrupt = app_package(d.path(), "corrupt.tpk", Architecture::Aarch64, &["app"]);
    corrupt_package(&corrupt, 0);
    let multiple = app_package(
        d.path(),
        "multiple.tpk",
        Architecture::Aarch64,
        &["app", "other"],
    );
    let os = os_package(d.path(), "os.tpk", Architecture::Aarch64);
    for (path, expected) in [
        (raw, "requires a .tpk file"),
        (d.path().join("missing.tpk"), "No such file"),
        (malformed, "read TPK envelope"),
        (corrupt, "HashMismatch"),
        (multiple, "exactly one component"),
        (os, "requires an app component"),
    ] {
        let out = cli(d.path())
            .args(["app", "deploy", "--box", "http://127.0.0.1:1"])
            .arg(&valid)
            .arg(&path)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains(expected) && stderr.contains(path.to_str().unwrap()),
            "{stderr}"
        );
        assert!(!stderr.contains("authenticate"), "{stderr}");
    }
    let out = cli(d.path())
        .args(["app", "deploy", "--remove"])
        .arg(&valid)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("file inputs cannot be used with --remove")
    );
}

#[test]
fn deploy_rejects_mixed_inputs_and_treats_dotted_names_as_app_ids() {
    let d = TempDir::new().unwrap();
    for inputs in [["app", "missing.tpk"], ["./missing", "app"]] {
        let out = cli(d.path())
            .args(["app", "deploy"])
            .args(inputs)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("separate invocations"));
    }
    let out = cli(d.path())
        .args(["app", "deploy", "--box", "http://127.0.0.1:1", "bad.name"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid app id 'bad.name'"));
}

#[test]
fn deploy_preflight_blocks_device_mutation() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let invalid = d.path().join("packages/aarch64-linux/hello-world.tpk");
    corrupt_package(&invalid, 0);
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"aarch64"}"#),
        ("200 OK", "{}"),
    ]);
    let out = cli(d.path())
        .args([
            "app",
            "deploy",
            "--remove",
            "--box",
            &url,
            "app",
            "hello-world",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("HashMismatch") && stderr.contains("hello-world/app.tpk"),
        "{stderr}"
    );
    assert!(DeviceClient::new(&url).unwrap().get_json("done").is_ok());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|r| r.line.starts_with("GET ")));

    for (id, arch, expected) in [
        (
            "app",
            Architecture::X86_64,
            "is for x86_64; device is aarch64",
        ),
        (
            "other",
            Architecture::Aarch64,
            "has app ID other, expected app",
        ),
    ] {
        app_package(
            &d.path().join("packages/aarch64-linux"),
            "app.tpk",
            arch,
            &[id],
        );
        let (url, server) = serve(vec![
            ("200 OK", r#"{"auth_disabled":true}"#),
            ("200 OK", r#"{"architecture":"aarch64"}"#),
            ("200 OK", "{}"),
        ]);
        let out = cli(d.path())
            .args(["app", "deploy", "--remove", "--box", &url, "app"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected) && stderr.contains("packages/app/app.tpk"),
            "{stderr}"
        );
        assert!(DeviceClient::new(&url).unwrap().get_json("done").is_ok());
        assert!(server
            .join()
            .unwrap()
            .iter()
            .all(|r| r.line.starts_with("GET ")));
    }

    app_package(
        &d.path().join("packages/aarch64-linux"),
        "app.tpk",
        Architecture::Aarch64,
        &["app"],
    );
    corrupt_package(&d.path().join("packages/x86_64-linux/app.tpk"), 0);
    let (arm_url, arm_server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"aarch64"}"#),
        ("200 OK", "{}"),
    ]);
    let (x86_url, x86_server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"x86_64"}"#),
        ("200 OK", "{}"),
    ]);
    let x86_url = x86_url.replace("127.0.0.1", "localhost");
    let out = cli(d.path())
        .args([
            "app", "deploy", "--remove", "--box", &arm_url, "--box", &x86_url, "app",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("HashMismatch") && stderr.contains("x86_64-linux/app/app.tpk"),
        "{stderr}"
    );
    for (url, server) in [(&arm_url, arm_server), (&x86_url, x86_server)] {
        assert!(DeviceClient::new(url).unwrap().get_json("done").is_ok());
        assert!(server
            .join()
            .unwrap()
            .iter()
            .all(|r| r.line.starts_with("GET ")));
    }
}

#[test]
fn deploy_collects_failures_after_other_hosts_finish() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    let (good_url, good_server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"aarch64"}"#),
        ("200 OK", r#"{"success":true,"app_id":"app"}"#),
        ("200 OK", "healthy"),
    ]);
    let (bad_url, bad_server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"aarch64"}"#),
        ("500 Internal Server Error", "install failed"),
    ]);
    let bad_url = bad_url.replace("127.0.0.1", "localhost");
    let out = cli(d.path())
        .args([
            "app", "deploy", "--box", &good_url, "--box", &bad_url, "app",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("127.0.0.1: deploy succeeded"), "{stderr}");
    assert!(stderr.contains("localhost: device HTTP 500"), "{stderr}");
    assert!(
        !stderr.contains(&good_url) && !stderr.contains(&bad_url),
        "{stderr}"
    );
    assert_eq!(good_server.join().unwrap().len(), 4);
    assert_eq!(bad_server.join().unwrap().len(), 3);
}

fn plugin_bin(dir: &Path, name: &str, body: &str) {
    script(&dir.join("bin").join(format!("teka-{name}")), body);
}

#[test]
fn plugins_dispatch_with_builtin_precedence() {
    let d = TempDir::new().unwrap();
    let bin = d.path().join("bin");
    let shadow = d.path().join("shadow");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&shadow).unwrap();
    for (parents, name, builtins) in [
        (&[][..], "foo", &["system", "app", "box", "help"][..]),
        (
            &["app"][..],
            "test",
            &["build", "list", "deploy", "help"][..],
        ),
        (&["app"][..], "another-name", &[][..]),
        (&["build"][..], "vm", &["init", "check", "help"][..]),
    ] {
        let plugin = [parents, &[name]].concat().join("-");
        plugin_bin(d.path(), &plugin, "printf '%s\\n' \"$@\"; exit 7");
        script(&shadow.join(format!("teka-{plugin}")), "exit 99");
        for args in [
            vec!["init"],
            vec!["check"],
            vec!["cmd", "--", "two words", "--flag", ""],
            vec!["--help"],
        ] {
            let out = cli(d.path())
                .env("PATH", std::env::join_paths([&bin, &shadow]).unwrap())
                .args(parents)
                .arg(name)
                .args(&args)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(7), "{out:?}");
            assert_eq!(out.stdout, format!("{}\n", args.join("\n")).as_bytes());
        }
        for builtin in builtins {
            plugin_bin(
                d.path(),
                &[parents, &[*builtin]].concat().join("-"),
                "exit 99",
            );
            let mut command = cli(d.path());
            command.env("PATH", &bin).args(parents).arg(builtin);
            if *builtin != "help" {
                command.arg("--help");
            }
            success(&command.output().unwrap());
        }
    }
    plugin_bin(d.path(), "missing", "exit 99");
    for args in [
        &["app", "missing", "init"][..],
        &["app", "build", "--unknown"],
        &["system"],
        &["nope"],
    ] {
        let out = cli(d.path()).env("PATH", &bin).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        if args.contains(&"missing") {
            assert_eq!(out.stderr, b"teka: error: unknown command 'missing'\n");
        } else if args == ["nope"] {
            assert_eq!(out.stderr, b"teka: error: unknown command 'nope'\n");
        }
    }
}

#[test]
fn runner_plugin_preserves_arguments_and_exit_status() {
    let d = TempDir::new().unwrap();
    let bin = d.path().join("bin");
    fs::create_dir(&bin).unwrap();
    plugin_bin(d.path(), "runner", "printf '%s\\n' \"$@\"; exit 7");
    let args = ["--", "python3", "app.py", "two words", ""];
    for nested in [false, true] {
        let mut command = if nested {
            let mut command = cli(d.path());
            command.env("PATH", &bin).arg("runner");
            command
        } else {
            Command::new(bin.join("teka-runner"))
        };
        let output = command.args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(output.stdout, format!("{}\n", args.join("\n")).as_bytes());
    }
}

#[test]
fn tpk_is_builtin_and_package_is_not() {
    let d = TempDir::new().unwrap();
    let out = cli(d.path()).args(["tpk", "--help"]).output().unwrap();
    success(&out);
    assert!(String::from_utf8_lossy(&out.stdout).contains("teka tpk <COMMAND>"));
    let out = cli(d.path())
        .env("PATH", d.path())
        .args(["package", "--help"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn vm_plugin_usage_matches_invocation() {
    let d = TempDir::new().unwrap();
    let bin = d.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let plugin = bin.join("teka-build-vm");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_teka"), &plugin).unwrap();
    for (args, usage) in [
        (vec!["--help"], "teka build vm <COMMAND>"),
        (vec!["check", "--help"], "teka build vm check"),
        (vec!["help", "check"], "teka build vm check"),
    ] {
        let out = cli(d.path())
            .args(["build", "vm"])
            .args(args)
            .output()
            .unwrap();
        success(&out);
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(&format!("Usage: {usage}\n")),
            "{out:?}"
        );
    }
    let out = cli(d.path())
        .args(["build", "vm", "check", "--invalid"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Usage: teka build vm check\n"),
        "{out:?}"
    );

    let out = Command::new(&plugin)
        .args(["check", "--help"])
        .output()
        .unwrap();
    success(&out);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Usage: teka-build-vm check\n"),
        "{out:?}"
    );
}

#[test]
fn nested_plugins_appear_only_in_their_parent_help() {
    let d = TempDir::new().unwrap();
    let bin = d.path().join("bin");
    let shadow = d.path().join("shadow");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&shadow).unwrap();
    for name in [
        "app-test",
        "app-another-name",
        "app-build",
        "app-help",
        "extra",
        "system-tool",
    ] {
        plugin_bin(d.path(), name, "echo ran > plugin-ran");
    }
    script(&shadow.join("teka-app-test"), "exit 99");
    fs::write(
        bin.join("teka-app-test.completion.json"),
        r#"{"version":1,"about":"Nested test plugin"}"#,
    )
    .unwrap();
    fs::write(
        shadow.join("teka-app-test.completion.json"),
        r#"{"version":1,"about":"Shadow plugin"}"#,
    )
    .unwrap();
    for args in [
        vec![],
        vec!["--help"],
        vec!["app"],
        vec!["app", "--help"],
        vec!["help", "app"],
    ] {
        let out = cli(d.path())
            .env("PATH", std::env::join_paths([&bin, &shadow]).unwrap())
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(if args == ["app"] { 2 } else { 0 }));
        let help = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!help.contains("app-test"), "{help}");
        assert!(!help.contains("app-build"), "{help}");
        assert!(!help.contains("app-help"), "{help}");
        assert!(!help.contains("Shadow plugin"), "{help}");
        if args.contains(&"app") {
            assert!(help.contains("Nested test plugin"), "{help}");
            assert!(help.contains("another-name"), "{help}");
            assert!(!help.contains("extra"), "{help}");
        } else {
            assert!(help.contains("extra"), "{help}");
            assert!(help.contains("system-tool"), "{help}");
            assert!(!help.contains("Nested test plugin"), "{help}");
        }
    }
    assert!(!d.path().join("plugin-ran").exists());
}

#[test]
fn plugin_help_uses_metadata_and_command_styles_without_running_plugins() {
    let d = TempDir::new().unwrap();
    let bin = d.path().join("bin");
    fs::create_dir(&bin).unwrap();
    plugin_bin(d.path(), "extra", "echo ran > plugin-ran");
    plugin_bin(d.path(), "plain", "echo ran > plugin-ran");
    fs::write(
        bin.join("teka-extra.completion.json"),
        r#"{"version":1,"about":"Report build status"}"#,
    )
    .unwrap();
    fs::write(bin.join("teka-plain.completion.json"), "invalid").unwrap();
    for color in [false, true] {
        let mut command = cli(d.path());
        command
            .env("PATH", &bin)
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR_FORCE")
            .env("TERM", "xterm")
            .arg("--help");
        if color {
            command.env("CLICOLOR_FORCE", "1");
        } else {
            command.env("NO_COLOR", "1");
        }
        let out = command.output().unwrap();
        success(&out);
        let help = String::from_utf8(out.stdout).unwrap();
        if color {
            assert!(help.contains("\x1b[1m\x1b[4mPlugins:\x1b[0m"));
            assert!(help.contains("\x1b[1mextra\x1b[0m"));
        } else {
            assert!(
                help.contains("Plugins:\n  extra  Report build status\n  plain  External plugin\n"),
                "{help:?}"
            );
            assert!(!help.contains('\x1b'));
        }
    }
    assert!(!d.path().join("plugin-ran").exists());
}

fn system_cli(dir: &Path) -> Command {
    let mut command = cli(dir);
    command
        .env("TEKA_UPDATE_POLL_MS", "10")
        .env("TEKA_UPDATE_WAIT_SEC", "5");
    command
}

#[test]
fn plugins_in_empty_path_entries_are_listed_and_dispatched() {
    let d = TempDir::new().unwrap();
    script(&d.path().join("teka-local"), "exit 7");
    for path in ["", ":/usr/bin", "/usr/bin:"] {
        let out = cli(d.path())
            .env("PATH", path)
            .arg("--help")
            .output()
            .unwrap();
        success(&out);
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("Plugins:\n  local  External plugin\n")
        );
        let out = cli(d.path())
            .env("PATH", path)
            .arg("local")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(7));
    }
}

#[test]
fn system_status_prints_json_and_update_streams() {
    let d = TempDir::new().unwrap();
    let image = os_package(d.path(), "update.tpk", Architecture::X86_64);
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"hostname":"localhost"}"#),
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"version":"1.0","ok":true}"#),
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"amd64"}"#),
        (
            "200 OK",
            r#"{"status":"STAGED","version":"test","reboot_scheduled":false}"#,
        ),
    ]);
    success(
        &cli(d.path())
            .env("TEKA_BOX", "http://127.0.0.1:1")
            .args(["box", "select", &url])
            .output()
            .unwrap(),
    );
    let out = system_cli(d.path())
        .args(["system", "status"])
        .output()
        .unwrap();
    success(&out);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["ok"],
        true
    );
    let out = system_cli(d.path())
        .args([
            "system",
            "update",
            "--no-reboot",
            "--wait",
            "--box",
            &url,
            image.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    success(&out);
    let requests = &server.join().unwrap()[2..];
    assert_eq!(requests[1].line, "GET /api/v1/system/status HTTP/1.1");
    assert_eq!(requests[3].line, "GET /api/v1/system/status HTTP/1.1");
    assert_eq!(
        requests[4].line,
        "POST /api/v1/system/update?reboot=false HTTP/1.1"
    );
    assert_eq!(requests[4].body, fs::read(&image).unwrap());
}

#[test]
fn system_update_login_and_http_errors() {
    let d = TempDir::new().unwrap();
    let image = os_package(d.path(), "update.tpk", Architecture::X86_64);
    let (url, server) = serve(vec![
        ("200 OK", r#"{"enforcement":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"architecture":"x86_64"}"#),
        (
            "200 OK",
            r#"{"status":"NOOP","version":"test","reboot_scheduled":false}"#,
        ),
    ]);
    success(
        &system_cli(d.path())
            .env("TEKA_PASSWORD", "secret")
            .args(["system", "update", "--wait", "--box", &url])
            .arg(&image)
            .output()
            .unwrap(),
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[1].line, "POST /api/v1/auth/login HTTP/1.1");
    assert_eq!(requests[2].line, "GET /api/v1/system/status HTTP/1.1");
    assert_eq!(requests[3].body, fs::read(&image).unwrap());
    let (url, server) = serve(vec![("401 Unauthorized", "nope")]);
    let out = system_cli(d.path())
        .args(["system", "status", "--box", &url])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("401"));
    server.join().unwrap();
}

const REBOOTING_UPDATE: (&str, &str) = (
    "200 OK",
    r#"{"status":"STAGED","version":"new","reboot_scheduled":true}"#,
);

#[test]
fn system_update_fails_when_requested_reboot_is_not_scheduled() {
    let d = TempDir::new().unwrap();
    let image = os_package(d.path(), "update.tpk", Architecture::X86_64);
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"x86_64"}"#),
        (
            "200 OK",
            r#"{"status":"STAGED","version":"new","reboot_scheduled":false}"#,
        ),
    ]);
    let out = system_cli(d.path())
        .args(["system", "update", "--box", &url])
        .arg(image)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("staged but reboot was not scheduled"));
    server.join().unwrap();
}

#[test]
fn system_update_wait_commits_after_reboot() {
    let d = TempDir::new().unwrap();
    let image = os_package(d.path(), "update.tpk", Architecture::X86_64);
    let (url, server) = serve(vec![
        ("200 OK", r#"{"enforcement":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"architecture":"x86_64"}"#),
        REBOOTING_UPDATE,
        ("503 Service Unavailable", "restarting"),
        ("200 OK", r#"{"enforcement":true}"#),
        ("200 OK", "{}"),
        ("200 OK", r#"{"status":"COMMITTED","version":"new"}"#),
    ]);
    let out = system_cli(d.path())
        .env("TEKA_PASSWORD", "selected-password")
        .args([
            "system",
            "update",
            "--wait",
            "--box",
            &url,
            image.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    success(&out);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("STAGED"));
    assert!(stdout.contains("COMMITTED"));
    let logins: Vec<serde_json::Value> = server
        .join()
        .unwrap()
        .iter()
        .filter(|request| request.line.contains("/auth/login"))
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect();
    assert_eq!(
        logins,
        vec![serde_json::json!({"password": "selected-password"}); 2]
    );
}

#[test]
fn system_update_wait_aborts_on_unhealthy() {
    let d = TempDir::new().unwrap();
    let image = os_package(d.path(), "update.tpk", Architecture::X86_64);
    for (health, message) in [
        (
            ("200 OK", r#"{"failed_units":["a.service","b.service"]}"#),
            "system update new failed (failed units: a.service, b.service)",
        ),
        (
            ("503 Service Unavailable", "restarting"),
            "system update new failed",
        ),
    ] {
        let (url, server) = serve(vec![
            ("200 OK", r#"{"auth_disabled":true}"#),
            ("200 OK", r#"{"architecture":"x86_64"}"#),
            REBOOTING_UPDATE,
            ("200 OK", r#"{"auth_disabled":true}"#),
            ("200 OK", r#"{"status":"FAILED","version":"new"}"#),
            health,
        ]);
        let out = system_cli(d.path())
            .args(["system", "update", "--wait", "--box", &url])
            .arg(&image)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains(message));
        assert_eq!(
            server.join().unwrap().last().unwrap().line,
            "GET /api/v1/system/health HTTP/1.1"
        );
    }
}

#[test]
fn system_update_wait_detects_rollback() {
    let d = TempDir::new().unwrap();
    let image = os_package(d.path(), "update.tpk", Architecture::X86_64);
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"x86_64"}"#),
        REBOOTING_UPDATE,
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"status":"ROLLED_BACK","version":"new"}"#),
    ]);
    let out = system_cli(d.path())
        .args([
            "system",
            "update",
            "--wait",
            "--box",
            &url,
            image.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("rolled back"));
    server.join().unwrap();
}

#[test]
fn system_update_rejects_invalid_packages_before_contacting_device() {
    let d = TempDir::new().unwrap();
    let valid = os_package(d.path(), "valid.tpk", Architecture::X86_64);
    let raw = d.path().join("os.raw");
    std::os::unix::fs::symlink(&valid, &raw).unwrap();
    let invalid_extension = d.path().join("update.invalid");
    fs::copy(&valid, &invalid_extension).unwrap();
    let malformed = d.path().join("malformed.tpk");
    fs::write(&malformed, b"not an archive").unwrap();
    let directory = d.path().join("directory.tpk");
    fs::create_dir(&directory).unwrap();
    let app = app_package(d.path(), "app.tpk", Architecture::X86_64, &["app"]);
    let multiple = app_package(
        d.path(),
        "multiple.tpk",
        Architecture::X86_64,
        &["app", "other"],
    );
    let image_digest = os_package(d.path(), "image-digest.tpk", Architecture::X86_64);
    corrupt_package(&image_digest, 0);
    let uki_digest = os_package(d.path(), "uki-digest.tpk", Architecture::X86_64);
    corrupt_package(&uki_digest, 1);
    for (path, expected) in [
        (raw, "requires a .tpk file"),
        (invalid_extension, "requires a .tpk file"),
        (malformed, "read TPK envelope"),
        (directory, "input must be a regular file"),
        (app, "requires an OS component"),
        (multiple, "exactly one component"),
        (image_digest, "HashMismatch"),
        (uki_digest, "HashMismatch"),
    ] {
        let out = system_cli(d.path())
            .args(["system", "update", "--box", "http://127.0.0.1:1"])
            .arg(&path)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains(expected)
                && stderr.contains(path.file_name().unwrap().to_str().unwrap()),
            "{stderr}"
        );
    }
}

#[test]
fn system_update_rejects_architecture_before_upload() {
    let d = TempDir::new().unwrap();
    let image = os_package(d.path(), "update.tpk", Architecture::X86_64);
    let (url, server) = serve(vec![
        ("200 OK", r#"{"auth_disabled":true}"#),
        ("200 OK", r#"{"architecture":"arm64"}"#),
        ("200 OK", "{}"),
    ]);
    let out = system_cli(d.path())
        .args(["system", "update", "--box", &url])
        .arg(&image)
        .output()
        .unwrap();
    assert!(DeviceClient::new(&url).unwrap().get_json("done").is_ok());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("is for x86_64; device is aarch64"));
    assert!(server
        .join()
        .unwrap()
        .iter()
        .all(|r| r.line.starts_with("GET ")));
}

#[test]
fn system_requires_host() {
    let d = TempDir::new().unwrap();
    let out = system_cli(d.path())
        .env("TEKA_HOST", "http://127.0.0.1:1")
        .args(["system", "status"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let config = d.path().join("config/teka/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "{").unwrap();
    let out = system_cli(d.path())
        .args(["system", "status", "--box", "box"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid configuration"));

    fs::write(
        &config,
        r#"{"future_field":true,"selected_devices":["box?token=secret"]}"#,
    )
    .unwrap();
    let out = system_cli(d.path())
        .args(["system", "status"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("invalid selected_devices entry"));
    assert!(stderr.contains("need --box"));
    assert!(!stderr.contains("secret"));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn app_build_and_deploy_use_system_nix_without_invoking_the_vm_plugin() {
    let d = TempDir::new().unwrap();
    apps_flake(d.path());
    plugin_bin(d.path(), "build-vm", "exit 99");
    for target in ["aarch64", "x86_64"] {
        let out = cli(d.path())
            .env("TEKA_BUILD_VM", "always")
            .env("MOCK_SYSTEM", "aarch64-darwin")
            .args(["app", "build", "app", "--arch", target])
            .output()
            .unwrap();
        success(&out);
        let architecture = if target == "aarch64" {
            r#"{"architecture":"aarch64"}"#
        } else {
            r#"{"architecture":"x86_64"}"#
        };
        let (url, server) = serve(vec![
            ("200 OK", r#"{"auth_disabled":true}"#),
            ("200 OK", architecture),
            ("200 OK", r#"{"success":true,"app_id":"app"}"#),
            ("200 OK", "healthy"),
        ]);
        let out = cli(d.path())
            .env("TEKA_BUILD_VM", "always")
            .env("MOCK_SYSTEM", "aarch64-darwin")
            .args(["app", "deploy", "app", "--box", &url])
            .output()
            .unwrap();
        success(&out);
        assert_eq!(
            server.join().unwrap()[2].body,
            fs::read(d.path().join(format!("packages/{target}-linux/app.tpk"))).unwrap()
        );
        let calls = fs::read_to_string(d.path().join("calls")).unwrap();
        assert!(calls.contains("builder\naarch64-darwin\n"), "{calls}");
        assert!(
            calls.contains(&format!("targetSystems\n[\"{target}-linux\"]\n")),
            "{calls}"
        );
        assert!(calls.contains("--out-link\nresult"), "{calls}");
        assert!(
            !calls.contains("--store") && !calls.contains("--builders"),
            "{calls}"
        );
    }
}
