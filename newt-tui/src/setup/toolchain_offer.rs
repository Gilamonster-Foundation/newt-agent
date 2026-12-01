//! Unboxing's build-toolchain step (#3371): say which of this repository's
//! build programs the confined build lane cannot launch, and offer the guided
//! admission that fixes it.
//!
//! With an operator key and a terminal, setup asks about each such program
//! and, on an explicit yes, runs `newt toolchain admit <program>` right here:
//! the same command the operator would type, with the same review and the
//! same signature prompt. Setup itself never signs, never creates a key and
//! writes no policy; a blank or any other answer admits nothing. Without a
//! key (a first run, before any session) the offer is the command to run
//! later.

use super::{decide, interaction_form, Operator};
use newt_core::toolchains::launch::{LaunchDenial, Unlaunchable};

pub(super) fn offer(op: &Operator<'_>) {
    use std::io::IsTerminal as _;
    let has_key =
        newt_core::Config::user_config_dir().is_some_and(|dir| dir.join("identity.pem").is_file());
    let found = newt_core::toolchains::launch::unlaunchable(std::path::Path::new("."));
    for line in lines(&found, has_key) {
        op.say(&line);
    }
    if has_key && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        review(op, &found, &admit_in_this_terminal);
    }
}

/// Ask about each program the lane cannot launch, and run the guided
/// admission for the ones the operator says yes to. `admit` runs it and says
/// whether the policy was signed.
fn review(op: &Operator<'_>, found: &[Unlaunchable], admit: &dyn Fn(&str) -> bool) {
    for program in found
        .iter()
        .filter(|program| program.denial == LaunchDenial::OutsideReadSet)
    {
        let asked = decide(
            op,
            &interaction_form::confirm(
                format!("Admit {} for confined builds now?", program.name),
                "Runs `newt toolchain admit`: it copies the toolchain, shows what will be signed and asks again before signing.",
                "yes, start the admission",
                "no, not now",
            ),
            None,
        );
        // Esc or a closed input ends the offers; it must not undo setup.
        let Ok(yes) = asked else { return };
        if yes {
            op.say(if admit(&program.name) {
                "  Admitted. Restart newt sessions to use it."
            } else {
                "  Not admitted; nothing was signed. `newt toolchain admit` can be run again later."
            });
        }
    }
}

/// Run `newt toolchain admit <program>` as this binary, on this terminal.
/// The child owns the review and the signature prompt.
fn admit_in_this_terminal(program: &str) -> bool {
    std::env::current_exe()
        .and_then(|newt| {
            std::process::Command::new(newt)
                .args(["toolchain", "admit", program])
                .status()
        })
        .is_ok_and(|status| status.success())
}

/// What to tell the operator. Empty when the lane can launch everything it
/// can find: a program that is not installed at all is not setup's to admit.
fn lines(found: &[Unlaunchable], has_key: bool) -> Vec<String> {
    let admittable: Vec<&Unlaunchable> = found
        .iter()
        .filter(|program| program.denial == LaunchDenial::OutsideReadSet)
        .collect();
    if admittable.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![
        "Build toolchains: this repository's build runs programs the confined build lane cannot launch."
            .to_string(),
    ];
    for program in &admittable {
        lines.push(format!(
            "  {} at {}",
            program.name,
            program
                .path
                .as_deref()
                .map_or_else(String::new, |path| path.display().to_string())
        ));
    }
    let commands: Vec<String> = admittable
        .iter()
        .map(|program| format!("`newt toolchain admit {}`", program.name))
        .collect();
    lines.push(if has_key {
        format!(
            "  Admitting one is {}. You review and sign it there; setup signs nothing.",
            commands.join(" or ")
        )
    } else {
        format!(
            "  Your operator key is created by your first session. After it, run {}. \
             Setup signs nothing and creates no key.",
            commands.join(" or ")
        )
    });
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outside(name: &str) -> Unlaunchable {
        Unlaunchable {
            name: name.to_string(),
            path: Some(format!("/home/op/.nvm/versions/node/v22/bin/{name}").into()),
            denial: LaunchDenial::OutsideReadSet,
        }
    }

    #[test]
    fn nothing_is_said_when_the_lane_can_launch_what_is_installed() {
        assert!(lines(&[], true).is_empty());
        let missing = Unlaunchable {
            name: "pnpm".to_string(),
            path: None,
            denial: LaunchDenial::NotFound,
        };
        assert!(lines(&[missing], true).is_empty());
    }

    #[test]
    fn the_offer_is_the_command_and_setup_signs_nothing() {
        let said = lines(&[outside("node"), outside("npm")], true).join("\n");
        assert!(said.contains("node at /home/op/.nvm/versions/node/v22/bin/node"));
        assert!(said.contains("`newt toolchain admit node` or `newt toolchain admit npm`"));
        assert!(said.contains("setup signs nothing"));
    }

    /// Only an explicit yes starts an admission, each program is asked about
    /// on its own, and a program that is merely not installed is not offered.
    #[test]
    fn only_an_explicit_yes_starts_an_admission() {
        use crate::setup::operator::Script;
        let missing = Unlaunchable {
            name: "pnpm".to_string(),
            path: None,
            denial: LaunchDenial::NotFound,
        };
        let found = [outside("node"), missing, outside("npm")];
        for (answers, expected) in [
            (&["yes", "no"][..], vec!["node"]),
            (&["no", "yes"][..], vec!["npm"]),
            (&["", "maybe"][..], vec![]),
            (&["yes", "yes"][..], vec!["node", "npm"]),
        ] {
            let script = Script::new(answers);
            let admitted = std::cell::RefCell::new(Vec::new());
            review(&script.operator(), &found, &|name| {
                admitted.borrow_mut().push(name.to_string());
                name == "node"
            });
            assert_eq!(*admitted.borrow(), expected, "{answers:?}");
            let said = script.output.borrow().join("\n");
            assert_eq!(
                said.contains("Admitted. Restart"),
                expected.contains(&"node"),
                "{said}"
            );
            assert_eq!(
                said.contains("nothing was signed"),
                expected.contains(&"npm"),
                "{said}"
            );
        }
    }

    #[test]
    fn without_an_operator_key_the_offer_waits_for_the_first_session() {
        let said = lines(&[outside("node")], false).join("\n");
        assert!(said.contains("created by your first session"));
        assert!(said.contains("`newt toolchain admit node`"));
        assert!(said.contains("creates no key"));
    }
}
