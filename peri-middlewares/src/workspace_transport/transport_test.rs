use super::*;
use location::Location;

fn request(script: &str, cwd: Option<&str>) -> BashRequest {
    BashRequest {
        script: script.to_owned(),
        cwd: cwd.map(str::to_owned),
        timeout: Some(Duration::from_secs(8)),
    }
}

#[test]
fn rejects_ambiguous_directories_and_invalid_probe_results() {
    for root in ["", "relative", "//etc", "/dir\nfoo", "/a/../b"] {
        assert!(Location::new(root, ".").is_err());
    }
    for start in ["", "../other", "/tmp", "a//b", "a\nb"] {
        assert!(Location::new("/srv/api", start).is_err());
    }
    let location = Location::new("/srv/api", ".").unwrap();
    for cwd in ["../other", "/srv/api-evil", "a\nb"] {
        assert!(location
            .script("/srv/api", "/srv/api", &request("true", Some(cwd)))
            .is_err());
    }
    for data in [
        "/srv\n/srv2\n",
        "/srv\n/other\n",
        "banner\n/srv\n/srv\n",
        "/a\n/a",
    ] {
        assert!(location::parse_probe(data.as_bytes()).is_err());
    }
    assert!(location::parse_probe(b"/\n/work\n").is_ok());
}

#[tokio::test]
async fn host_profile_never_executes_commands_or_accepts_ambiguous_routing() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".ssh");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("known_hosts"), "fixture.invalid fake").unwrap();
    for directive in [
        "ProxyCommand non-existent",
        "Match exec false",
        "Include bad",
        "RemoteCommand cd /",
        "HostName -o",
        "Port 0",
    ] {
        std::fs::write(
            dir.join("config"),
            format!("Host test\nUser fixture\n{directive}\n"),
        )
        .unwrap();
        assert!(ssh::Ssh::resolve_in("test".into(), home.path().into())
            .await
            .is_err());
    }
    for host in ["-o", "host\n", "a@b@c", "foo;exit", "a b"] {
        assert!(ssh::Ssh::resolve_in(host.into(), home.path().into())
            .await
            .is_err());
    }
}

#[tokio::test]
async fn deadline_and_cancel_do_not_report_exit() {
    let (tx, _rx) = mpsc::channel(1);
    let token = CancellationToken::new();
    let err = guarded(
        std::future::pending(),
        &tx,
        Some(Duration::from_millis(1)),
        token.clone(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("timed out"));
    token.cancel();
    let err = guarded(async { Ok(0) }, &tx, None, token)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"));
}

#[cfg(unix)]
#[test]
fn literal_paths_and_per_call_cwd_are_rechecked_in_real_bash() {
    use std::{fs, os::unix::fs::symlink, process::Command};
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap().join("root");
    let nested = root.join("service '一' $HOME $(echo bad)");
    fs::create_dir_all(nested.join("sub")).unwrap();
    fs::create_dir(nested.join("-")).unwrap();
    symlink(&nested, root.join("current")).unwrap();
    symlink(base.path(), nested.join("other")).unwrap();
    let loc = Location::new(root.to_str().unwrap(), "current").unwrap();
    let run = |script: String| {
        Command::new("bash")
            .args(["--noprofile", "--norc", "-p", "-c", &script])
            .output()
            .unwrap()
    };
    // An older system Bash (e.g. on macOS) may not implement cd -e.
    // A target missing that option must stop before executing the request.
    if !run("builtin cd -Pe -- .".into()).status.success() {
        assert_eq!(run(loc.probe()).status.code(), Some(71));
        let result = run(loc
            .script("/root", "/root", &request("echo BAD", None))
            .unwrap());
        assert_eq!(result.status.code(), Some(71));
        assert!(result.stdout.is_empty());
        return;
    }
    let (r, cwd) = location::parse_probe(&run(loc.probe()).stdout).unwrap();
    assert_eq!(cwd, nested.to_str().unwrap());
    let exec = |body, dir| run(loc.script(&r, &cwd, &request(body, dir)).unwrap());
    assert_eq!(exec("cd / && pwd", None).stdout, b"/\n");
    assert_eq!(exec("pwd -P", None).stdout, format!("{cwd}\n").as_bytes());
    assert_eq!(
        exec("pwd -P", Some("sub")).stdout,
        format!("{cwd}/sub\n").as_bytes()
    );
    assert_eq!(
        exec("pwd -P", Some("-")).stdout,
        format!("{cwd}/-\n").as_bytes()
    );
    assert_eq!(exec("pwd -P", Some(&r)).stdout, format!("{r}\n").as_bytes());
    assert_eq!(exec("echo BAD", Some("other")).status.code(), Some(76));
    fs::remove_file(root.join("current")).unwrap();
    symlink(&root, root.join("current")).unwrap();
    let drift = exec("echo BAD", None);
    assert_eq!(drift.status.code(), Some(74));
    assert!(drift.stdout.is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "needs local OpenSSH server and non-root login; uses private pipes, no TCP"]
async fn openssh_pipe_round_trip() -> Result<()> {
    use std::{fs, process::Command};
    let temp = tempfile::tempdir()?;
    let d = temp.path().canonicalize()?;
    let base = d.to_str().unwrap();
    ensure!(
        base.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b)),
        "fixture needs simple TMPDIR"
    );
    let user = String::from_utf8(Command::new("id").arg("-un").output()?.stdout)?;
    let login = user.trim();
    ensure!(login != "root", "do not run as root");
    let dir = d.join(".ssh");
    fs::create_dir(&dir)?;
    for name in ["host", "client", "other"] {
        ensure!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(d.join(name))
                .status()?
                .success(),
            "keygen failed"
        );
    }
    let trust = |key: &str| -> Result<()> {
        fs::write(
            dir.join("known_hosts"),
            format!(
                "fixture.invalid {}",
                fs::read_to_string(d.join(format!("{key}.pub")))?
            ),
        )?;
        Ok(())
    };
    trust("host")?;
    let client = |key: &str| {
        fs::write(dir.join("config"), format!(
        "Host build-box\n HostName fixture.invalid\n User {login}\n Port 22\n IdentityFile \"{base}/{key}\"\n IdentitiesOnly yes\nHost *\n"
    ))
    };
    client("client")?;
    fs::write(d.join("server.conf"), format!(
        "HostKey {base}/host\nAuthorizedKeysFile {base}/client.pub\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\nPermitRootLogin no\nUsePAM no\nAllowUsers {login}\nDisableForwarding yes\nPermitTTY no\nPidFile {base}/sshd.pid\n"
    ))?;
    let root = d.join("root");
    let start = "service '一' $HOME $(echo bad)";
    fs::create_dir_all(root.join(start))?;
    let prepare_ssh = || async {
        let mut ssh = ssh::Ssh::resolve_in("build-box".into(), d.clone()).await?;
        ssh.test_wire = Some(format!(
            "ProxyCommand=/usr/sbin/sshd -i -f {base}/server.conf"
        ));
        probe(
            Endpoint::Ssh(ssh),
            Location::new(root.to_str().unwrap(), start)?,
            CancellationToken::new(),
        )
        .await
    };
    let prepared = prepare_ssh().await?;
    assert_eq!(prepared.cwd, root.join(start).to_str().unwrap());
    let run = |text: &'static str| {
        let transport = prepared.transport.clone();
        async move {
            let mut events = transport
                .exec(request(text, None), CancellationToken::new())
                .await?;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            while let Some(event) = events.next().await {
                match event? {
                    ExecEvent::Stdout(bytes) => stdout.extend(bytes),
                    ExecEvent::Stderr(bytes) => stderr.extend(bytes),
                    ExecEvent::Exit(code) => return Ok((stdout, stderr, code)),
                }
            }
            bail!("no terminal event")
        }
    };
    assert_eq!(run("cd / && pwd").await?.0, b"/\n");
    assert_eq!(
        run("pwd -P").await?.0,
        format!("{}\n", prepared.cwd).as_bytes()
    );
    assert_eq!(
        run("printf out; printf err >&2; exit 13").await?,
        (b"out".to_vec(), b"err".to_vec(), 13)
    );
    assert!(run("exit 255").await.is_err());
    trust("other")?;
    assert!(prepare_ssh().await.is_err());
    // A changed config cannot rebind an existing endpoint.
    assert_eq!(run("printf ok").await?.0, b"ok");
    trust("host")?;
    client("other")?;
    assert!(prepare_ssh().await.is_err());
    Ok(())
}
