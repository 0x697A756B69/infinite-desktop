//! mango: its config starts with `source=` of our file.

use super::Target;

pub const TARGET: Target = Target {
    name: "mango",
    main: "mango/config.conf",
    ours: "mango/infinite-desktop.conf",
    comment: "#",
    include: "source=~/.config/mango/infinite-desktop.conf",
    at_top: true,
    render,
    insert: None,
    warn: None,
    reload: "Reload mango's config, or log in again.",
};

fn render(exe: &str) -> String {
    let exe = super::sh(exe);
    let mut out = format!("exec_once={exe} daemon\n");
    for (key, command) in super::BINDS {
        out += &format!("# bind=SUPER,{key},spawn,{exe} {command}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_daemon_and_the_keys() {
        let text = render("/bin/i");
        assert!(text.starts_with(
            "exec_once=/bin/i daemon\n# bind=SUPER,Left,spawn,/bin/i navigate left\n"
        ));
        assert!(text.contains("\n# bind=SUPER,d,spawn,/bin/i toggle\n"));
    }
}
