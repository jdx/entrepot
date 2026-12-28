use std::process::Command;

fn entrepot(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_entrepot"))
        .args(args)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    (out.status.success(), text)
}

#[test]
fn the_specification_can_be_printed() {
    let (ok, spec) = entrepot(&["usage"]);
    assert!(ok && spec.contains("bin entrepot"), "{spec}");
}

#[test]
fn completions_can_be_printed() {
    let (ok, script) = entrepot(&["completion", "bash"]);
    assert!(ok && script.contains("entrepot"), "{script}");
}

#[test]
fn an_unknown_command_is_an_error() {
    assert!(!entrepot(&["no-such-command"]).0);
}
