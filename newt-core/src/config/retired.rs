//! Reject retired delegation settings instead of silently discarding an authority limit.

use crate::error::{NewtError, Result};
use std::path::Path;

const GUIDANCE: &str = concat!(
    "The [crew] and [crews.*] settings and the crew persona flag are retired. ",
    "Review and preserve any restrictions in your member roles and permissions ",
    "before removing these entries. Use /flock for members or ",
    "newt plan <file> --execute for reviewed plans."
);

/// Called only when a retired key is present, including an empty table or
/// a persona flag set to false. Never reinterpret it as approval.
pub(crate) fn reject<'de, D: serde::Deserializer<'de>>(_: D) -> std::result::Result<(), D::Error> {
    Err(serde::de::Error::custom(GUIDANCE))
}

/// Check the same user and project directories that used to supply drop-ins.
/// Do not read, import or rewrite the contents.
pub(super) fn check_drop_ins(user: Option<&Path>, project: Option<&Path>) -> Result<()> {
    for root in user.into_iter().chain(project.and_then(Path::parent)) {
        let dir = root.join("crews");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(NewtError::Config(format!(
                    "Cannot inspect {}: {error}",
                    dir.display()
                )))
            }
        };
        for entry in entries {
            let path = entry
                .map_err(|error| {
                    NewtError::Config(format!("Cannot inspect {}: {error}", dir.display()))
                })?
                .path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                return Err(NewtError::Config(format!(
                    "Retired member definition at {}. Move it out of this directory after \
                     reviewing its settings. {GUIDANCE}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    /// #3833: serde entry points must reject the same settings as runtime resolution.
    #[test]
    fn never_silently_accept_an_old_policy_or_role_flag() {
        for text in [
            "[crew]",
            "[crew.clamp]",
            "[crews]",
            "[crews.review]",
            "crew = false",
        ] {
            let error = toml::from_str::<Config>(text).unwrap_err().to_string();
            assert!(
                error.contains("/flock") && error.contains("restrictions"),
                "{error}"
            );
        }
        let role = crate::role_profile::RoleProfile::parse("+++\ncrew = true\n+++\nreview changes")
            .unwrap_err();
        assert!(role.to_string().contains("/flock"), "{role}");
        let clean = toml::to_string(&Config::default()).unwrap();
        assert!(!clean.contains("crew") && !clean.contains("retired_member_config"));
    }

    /// #3584: only the former TOML drop-ins require migration.
    #[test]
    fn archives_and_empty_directories_are_harmless() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("crews");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("plan.toml.bak"), "").unwrap();
        check_drop_ins(Some(root.path()), None).unwrap();
        std::fs::write(dir.join("plan.toml"), "").unwrap();
        let err = check_drop_ins(None, Some(&root.path().join("config.toml"))).unwrap_err();
        assert!(err.to_string().contains("plan.toml"));
    }
}

// Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:24 EST | Date: 2026-12-23
