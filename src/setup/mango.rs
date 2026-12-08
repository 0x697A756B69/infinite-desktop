//! mango: its config starts with `source=` of our file.

use super::keys::{self, Combo};
use super::{with_includes, Target};

pub const TARGET: Target = Target {
    name: "mango",
    main: "mango/config.conf",
    ours: "mango/infinite-desktop.conf",
    comment: "#",
    include: "source=~/.config/mango/infinite-desktop.conf",
    at_top: true,
    render,
    bound: |main| Some(parse(&with_includes(main, included))),
    duplicate: "what mango does with two identical keys is not checked yet",
    insert: None,
    warn: None,
    reload: "Reload mango's config, or log in again.",
};

fn render(exe: &str, binds: &[(Combo, String)]) -> String {
    let exe = super::sh(exe);
    let mut out = format!("exec_once={exe} daemon\n");
    for (combo, command) in binds {
        out += &format!("bind={},spawn,{exe} {command}\n", combo.mango());
    }
    out
}

fn included(line: &str) -> Vec<String> {
    let value = line
        .trim()
        .strip_prefix("source")
        .and_then(|rest| rest.trim_start().strip_prefix('='));
    value
        .map(|path| path.trim().to_string())
        .into_iter()
        .collect()
}

/// `bind=SUPER+SHIFT,Left,…` and its variants with flags (`bindl=`, `bindr=`…).
fn parse(lines: &[String]) -> Vec<Combo> {
    lines
        .iter()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            let flags = name.trim().strip_prefix("bind")?;
            if !flags.chars().all(|c| c.is_ascii_lowercase()) {
                return None;
            }
            let mut fields = value.split(',').map(str::trim);
            let (mods, key) = (fields.next()?, fields.next()?);
            let mods = mods.split('+').try_fold(0, |bits, m| {
                Some(
                    bits | if m.eq_ignore_ascii_case("none") {
                        0
                    } else {
                        keys::modifier(m)?
                    },
                )
            })?;
            Some(keys::bound(mods, key))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::keys::{SHIFT, SUPER};

    #[test]
    fn reads_binds_with_their_flags() {
        let text = "bind=SUPER,Return,spawn,kitty\nbindl=SUPER+SHIFT,Left,exchange_client,left\n\
                    # bind=SUPER,x,quit\nmousebind=SUPER,btn_left,moveresize,curmove\nbind=NONE,F1,spawn,x";
        let lines: Vec<String> = text.lines().map(String::from).collect();
        assert_eq!(
            parse(&lines),
            [
                keys::bound(SUPER, "Return"),
                keys::bound(SUPER | SHIFT, "Left"),
                keys::bound(0, "F1")
            ]
        );
        assert_eq!(included("source = ~/x.conf"), ["~/x.conf"]);
    }

    #[test]
    fn writes_the_daemon_and_the_keys() {
        let combo = Combo::parse("Super+Shift", false).unwrap().with("Up");
        let text = render("/bin/i", &[(combo, "navigate up".into())]);
        assert_eq!(
            text,
            "exec_once=/bin/i daemon\nbind=SUPER+SHIFT,Up,spawn,/bin/i navigate up\n"
        );
    }
}
