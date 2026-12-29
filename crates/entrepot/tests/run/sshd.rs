//! With a real `sshd`, run by this account on a free port.

use crate::world::{World, eventually, finish, signal, signal_group};
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Child, Command, Stdio};

struct Sshd(Child);

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Make the world's `ssh` the real one, connected to a server of its own.
fn start(world: &World) -> Option<Sshd> {
    let sshd = ["/usr/sbin/sshd", "/usr/bin/sshd"]
        .into_iter()
        .find(|path| fs::exists(path).unwrap_or(false));
    let Some(sshd) = sshd else {
        eprintln!("skipped: there is no sshd");
        return None;
    };
    let dir = world.dir.path().display().to_string();
    for key in ["host", "client"] {
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(format!("{dir}/{key}"))
            .status()
            .unwrap();
        assert!(status.success());
    }
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    world.write(
        "sshd_config",
        &format!(
            "ListenAddress 127.0.0.1\nPort {port}\nHostKey \"{dir}/host\"\nPidFile none\n\
             AuthorizedKeysFile \"{dir}/client.pub\"\nStrictModes no\nUsePAM no\n"
        ),
    );
    world.write(
        "ssh_config",
        &format!(
            "Host oak\nHostName 127.0.0.1\nPort {port}\nIdentityFile \"{dir}/client\"\nIdentitiesOnly yes\n\
             StrictHostKeyChecking no\nUserKnownHostsFile \"{dir}/known_hosts\"\n"
        ),
    );
    fs::remove_file(world.dir.path().join("bin/ssh")).unwrap();
    world.write(
        "bin/ssh",
        &format!("#!/bin/sh\nexec /usr/bin/ssh -F '{dir}/ssh_config' \"$@\"\n"),
    );
    fs::set_permissions(
        world.dir.path().join("bin/ssh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    // This account's real home is on the "worker", so keep out of it.
    world.write(
        "home/.config/entrepot/config.toml",
        &format!("worker = 'oak'\n[workers.oak]\nroot = '{dir}/worker/.cache/entrepot'\n"),
    );
    let server = Command::new(sshd)
        .args(["-D", "-e", "-f"])
        .arg(format!("{dir}/sshd_config"))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Sshd(server);
    eventually("sshd starts", || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    Some(server)
}

#[test]
fn through_a_real_ssh_connection() {
    let world = World::new();
    let Some(_sshd) = start(&world) else { return };
    world.write("repo/file", "changed\n");
    let result = world.sh("cat file; echo err >&2; exit 7");
    assert_eq!((result.code, &*result.stdout), (7, "changed\n"));
    assert!(result.stderr.ends_with("err\n"), "{}", result.stderr);
    // The connection is shared now, which must not change anything.
    assert_eq!(world.sh("cat file").stdout, "changed\n");

    let sleep = format!("87{}", std::process::id());
    for number in [libc::SIGINT, libc::SIGKILL] {
        let script = format!("setsid sleep {sleep} & echo ready; sleep {sleep}");
        let mut child = world.start(&script);
        let mut out = BufReader::new(child.stdout.take().unwrap());
        out.read_line(&mut String::new()).unwrap();
        eventually("all processes run", || world.alive(&sleep).len() >= 2);
        if number == libc::SIGINT {
            // As a terminal does it, so ssh gets it as well.
            signal_group(child.id(), number);
            let result = finish(child);
            assert_eq!(result.code, 130, "{}", result.stderr);
        } else {
            signal(child.id(), number);
            child.wait().unwrap();
        }
        eventually("all processes end", || world.alive(&sleep).is_empty());
    }

    // Losing the connection itself, which ends every run that shares it.
    let script = format!("echo ready; sleep {sleep}");
    let mut child = world.start(&script);
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut String::new()).unwrap();
    let control = world.runtime.path().join("entrepot");
    let config = world.dir.path().join("ssh_config");
    let stopped = Command::new("ssh")
        .arg("-F")
        .arg(&config)
        .args(["-O", "exit", "-o"])
        .arg(format!("ControlPath={}/%C", control.display()))
        .arg("oak")
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(stopped.success());
    let result = finish(child);
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(
        result.stderr.contains("lost the connection"),
        "{}",
        result.stderr
    );
    eventually("the command ends", || world.alive(&sleep).is_empty());
}
