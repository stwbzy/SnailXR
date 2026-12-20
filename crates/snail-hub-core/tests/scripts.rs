//! The administrator script is what the user pastes into a root shell, so its exact text is
//! pinned by snapshots (`SNAPSHOT_UPDATE=1 cargo test` rewrites them; review the diff) and
//! every variant must at least be valid bash.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use snail_hub_core::firewall::FirewallKind;
use snail_hub_core::net::Ipv4Cidr;
use snail_hub_core::paths::Paths;
use snail_hub_core::scripts::{build, Inputs, ScriptError, Selection};

const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn paths() -> Paths {
    Paths::from_lookup(|k| (k == "HOME").then(|| "/home/ana".to_owned())).unwrap()
}

fn inputs(paths: &Paths, firewalls: Vec<FirewallKind>) -> Inputs<'_> {
    Inputs {
        paths,
        firewalls,
        lan: Some("192.168.1.77/24".parse::<Ipv4Cidr>().unwrap()),
        firewalld_zone: None,
        helper_sha256: Some(SHA.to_owned()),
    }
}

fn snapshot(name: &str, text: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name);
    if std::env::var_os("SNAPSHOT_UPDATE").is_some() {
        std::fs::write(&path, text).unwrap();
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing snapshot {}", path.display()));
    assert_eq!(
        text, expected,
        "snapshot {name} changed; rerun with SNAPSHOT_UPDATE=1 and review the diff"
    );
}

fn bash_accepts(text: &str) {
    let mut child = Command::new("bash")
        .arg("-n")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("bash");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), text.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "bash -n: {}\n{text}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn check(name: &str, selection: Selection, firewalls: Vec<FirewallKind>) {
    let paths = paths();
    let script = build(selection, &inputs(&paths, firewalls)).unwrap();
    bash_accepts(&script.text);
    snapshot(name, &script.text);
}

const ALL: Selection = Selection {
    firewall: true,
    capture: true,
    uinput: true,
    standable_ports: false,
};

#[test]
fn everything_with_ufw() {
    check("all-ufw.sh", ALL, vec![FirewallKind::Ufw]);
}

#[test]
fn everything_with_firewalld() {
    check("all-firewalld.sh", ALL, vec![FirewallKind::Firewalld]);
}

#[test]
fn firewalld_script_includes_active_zone_when_known() {
    let paths = paths();
    let mut input = inputs(&paths, vec![FirewallKind::Firewalld]);
    input.firewalld_zone = Some("FedoraWorkstation".to_owned());
    let script = build(
        Selection {
            firewall: true,
            ..Selection::default()
        },
        &input,
    )
    .unwrap();
    bash_accepts(&script.text);
    assert!(script.text.contains("zone FedoraWorkstation"));
    assert_eq!(
        script
            .text
            .lines()
            .filter(|l| l.contains("--permanent --zone=FedoraWorkstation --add-rich-rule="))
            .count(),
        3
    );
}

#[test]
fn capture_only() {
    check(
        "capture.sh",
        Selection {
            capture: true,
            ..Selection::default()
        },
        Vec::new(),
    );
}

#[test]
fn uinput_only() {
    check(
        "uinput.sh",
        Selection {
            uinput: true,
            ..Selection::default()
        },
        Vec::new(),
    );
}

#[test]
fn standable_ports_only_is_valid_bash_and_deduplicates_ports() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("hub-standable-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bin_dir = dir.join("bin");
    let home = dir.join("home");
    let etc = dir.join("etc");
    let reserved = dir.join("reserved_ports");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&etc).unwrap();
    std::fs::write(&reserved, "39742,8080,39740-39741,8080\n").unwrap();

    // Fake sudo executes mkdir/tee/sysctl locally against temp dir.
    let sudo = bin_dir.join("sudo");
    std::fs::write(
        &sudo,
        "#!/usr/bin/env bash\n\
         cmd=$1; shift\n\
         case \"$cmd\" in\n\
             mkdir) exec /usr/bin/mkdir \"$@\" ;;\n\
             tee) exec /usr/bin/tee \"$@\" ;;\n\
             */sysctl|sysctl) exit 0 ;;\n\
             *) echo \"unexpected sudo $cmd\" >&2; exit 99 ;;\n\
         esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sysctl = bin_dir.join("sysctl");
    std::fs::write(&sysctl, "#!/usr/bin/env bash\nexit 0\n").unwrap();
    std::fs::set_permissions(&sysctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let paths = Paths::from_lookup(|k| match k {
        "HOME" => Some(home.to_string_lossy().into_owned()),
        "SNAILXR_SYSCONF_DIR" => Some(etc.to_string_lossy().into_owned()),
        "SNAILXR_RESERVED_PORTS_FILE" => Some(reserved.to_string_lossy().into_owned()),
        _ => None,
    })
    .unwrap();
    let script = build(
        Selection {
            standable_ports: true,
            ..Selection::default()
        },
        &inputs(&paths, Vec::new()),
    )
    .unwrap();
    bash_accepts(&script.text);

    let out = Command::new("bash")
        .arg("-c")
        .arg(&script.text)
        .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
        .env("SNAILXR_SBIN_DIRS", "")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let conf = std::fs::read_to_string(paths.standable_ports_conf()).unwrap();
    assert!(
        conf.contains("net.ipv4.ip_local_reserved_ports = 8080,39740-39742\n"),
        "expected deduplicated merged range, got:\n{conf}"
    );
    assert!(paths.install_state().join("root-standable-ports").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn capture_script_checks_setcap_before_running_sudo_install() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("hub-nosetcap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bin_dir = dir.join("bin");
    let home = dir.join("home");
    let prefix = dir.join("libexec/snailxr");
    let sudo_called = dir.join("sudo-was-called");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    // Populate a PATH with standard utilities EXCEPT setcap, plus a trap sudo.
    let sudo = bin_dir.join("sudo");
    std::fs::write(
        &sudo,
        format!(
            "#!/usr/bin/env bash\n: > '{}'\necho 'sudo must not be called' >&2\nexit 99\n",
            sudo_called.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&sudo, std::fs::Permissions::from_mode(0o755)).unwrap();

    let paths = Paths::from_lookup(|k| match k {
        "HOME" => Some(home.to_string_lossy().into_owned()),
        "SNAILXR_CAPTURE_PREFIX" => Some(prefix.to_string_lossy().into_owned()),
        _ => None,
    })
    .unwrap();
    let script = build(
        Selection {
            capture: true,
            ..Selection::default()
        },
        &inputs(&paths, Vec::new()),
    )
    .unwrap();
    bash_accepts(&script.text);

    // Run with PATH containing ONLY bin_dir (no setcap anywhere) and empty sbin override.
    let out = Command::new("/usr/bin/bash")
        .arg("-c")
        .arg(&script.text)
        .env("PATH", bin_dir.display().to_string())
        .env("SNAILXR_SBIN_DIRS", "")
        .output()
        .unwrap();
    assert!(!out.status.success(), "must fail when setcap is missing");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("missing_setcap") && stderr.contains("setcap"),
        "expected structured missing_setcap error, got: {stderr}"
    );
    assert!(
        !sudo_called.exists(),
        "sudo install must NEVER run before setcap is verified"
    );
    assert!(
        !paths.install_state().join("root-capture").exists(),
        "root-capture state must not be written before setcap is verified"
    );
    assert!(
        !paths.capture_helper().exists(),
        "capture helper must not be installed when setcap is missing"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn firewall_piece_without_an_active_firewall_adds_nothing_to_run() {
    let paths = paths();
    let script = build(
        Selection {
            firewall: true,
            ..Selection::default()
        },
        &inputs(&paths, Vec::new()),
    )
    .unwrap();
    assert!(
        !script.text.contains("sudo ufw") && !script.text.contains("firewall-cmd"),
        "{}",
        script.text
    );
    bash_accepts(&script.text);
}

#[test]
fn the_firewall_is_never_opened_to_everyone() {
    let paths = paths();
    let mut input = inputs(&paths, vec![FirewallKind::Ufw, FirewallKind::Firewalld]);
    input.lan = None;
    let error = build(
        Selection {
            firewall: true,
            ..Selection::default()
        },
        &input,
    )
    .unwrap_err();
    assert_eq!(error, ScriptError::LanRequired);

    let script = build(
        ALL,
        &inputs(&paths, vec![FirewallKind::Ufw, FirewallKind::Firewalld]),
    )
    .unwrap();
    for line in script.text.lines().filter(|l| l.contains("ufw allow")) {
        assert!(line.contains("from 192.168.1.0/24"), "{line}");
    }
}

#[test]
fn capture_needs_a_staged_helper_and_nothing_means_nothing() {
    let paths = paths();
    let mut input = inputs(&paths, Vec::new());
    input.helper_sha256 = None;
    assert_eq!(
        build(
            Selection {
                capture: true,
                ..Selection::default()
            },
            &input
        )
        .unwrap_err(),
        ScriptError::HelperNotStaged
    );
    assert_eq!(
        build(Selection::default(), &input).unwrap_err(),
        ScriptError::NothingSelected
    );
}

#[test]
fn a_home_with_quotes_and_spaces_cannot_break_out_of_the_script() {
    let paths =
        Paths::from_lookup(|k| (k == "HOME").then(|| "/home/o'brien $(touch pwned)".to_owned()))
            .unwrap();
    let script = build(ALL, &inputs(&paths, vec![FirewallKind::Ufw])).unwrap();
    bash_accepts(&script.text);
    assert!(
        !script.text.contains("'o'brien"),
        "an unescaped quote reached the script:\n{}",
        script.text
    );
}

#[test]
fn the_one_liner_runs_the_script_only_if_it_still_matches_in_bash_and_fish() {
    use snail_hub_core::scripts::AdminScript;
    use snail_hub_core::sha256::sha256_hex;

    let dir = std::env::temp_dir().join(format!("hub oneliner's {}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("snailxr-admin.sh");
    let text = "#!/usr/bin/env bash\necho ran-the-script\n".to_owned();
    let script = AdminScript {
        sha256: sha256_hex(text.as_bytes()),
        text,
    };
    std::fs::write(&file, &script.text).unwrap();
    let line = script.one_liner(&file);

    for shell in ["bash", "fish"] {
        if Command::new(shell).arg("--version").output().is_err() {
            eprintln!("{shell} not installed, skipping");
            continue;
        }
        std::fs::write(&file, &script.text).unwrap();
        let ok = Command::new(shell).args(["-c", &line]).output().unwrap();
        assert!(
            ok.status.success(),
            "{shell}: {}",
            String::from_utf8_lossy(&ok.stderr)
        );
        assert!(
            String::from_utf8_lossy(&ok.stdout).contains("ran-the-script"),
            "{shell} did not run it"
        );

        std::fs::write(&file, "#!/usr/bin/env bash\necho tampered\n").unwrap();
        let refused = Command::new(shell).args(["-c", &line]).output().unwrap();
        assert!(!refused.status.success(), "{shell} ran a modified script");
        assert!(!String::from_utf8_lossy(&refused.stdout).contains("tampered"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}
