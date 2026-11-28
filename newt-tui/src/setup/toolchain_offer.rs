//! Unboxing's build-toolchain step (#3371): say which of this repository's
//! build programs the confined build lane cannot launch, and offer the guided
//! admission that fixes it.
//!
//! The offer is the command to run. Admission ends in a signature, and only
//! the operator, at a terminal, running `newt toolchain admit` can give one:
//! setup never signs, never creates a key, and writes no policy.

use super::Operator;
use newt_core::toolchains::launch::{LaunchDenial, Unlaunchable};

pub(super) fn offer(op: &Operator<'_>) {
    let has_key =
        newt_core::Config::user_config_dir().is_some_and(|dir| dir.join("identity.pem").is_file());
    let found = newt_core::toolchains::launch::unlaunchable(std::path::Path::new("."));
    for line in lines(&found, has_key) {
        op.say(&line);
    }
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
            "  To admit one, run {}. You review and sign it there; setup signs nothing.",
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

    #[test]
    fn without_an_operator_key_the_offer_waits_for_the_first_session() {
        let said = lines(&[outside("node")], false).join("\n");
        assert!(said.contains("created by your first session"));
        assert!(said.contains("`newt toolchain admit node`"));
        assert!(said.contains("creates no key"));
    }
}
