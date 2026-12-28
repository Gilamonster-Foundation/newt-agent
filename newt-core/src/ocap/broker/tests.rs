//! #1599. All broker fixtures use synthetic values and a request sink.
//! A successful session must never send the destination or response body
//! over the child channel, even when a grant permits the host request.

use super::super::{scoped_session_disclosure, session_disclosure_filter, verify_b1};
use super::*;
use crate::event_journal::{head_path, read_head, read_jsonl, verify_chain};
use agent_mesh_protocol::{CountBound, Scope};
use std::fs;
use tempfile::tempdir;

pub(super) const LABEL: &str = "fixture-status";
pub(super) const VALUE: &str = "synthetic-test-value-1599";
pub(super) const TARGET: &str = "https://service.example.test/ready";

pub(super) fn approval<'a>(
    credential: &'a ScopedCredential,
    grant: &'a Caveats,
    dir: &'a Path,
) -> ApprovedGet<'a> {
    ApprovedGet {
        credential,
        destination: reqwest::Url::parse(TARGET).unwrap(),
        grant,
        audit_dir: dir,
    }
}

pub(super) fn credential() -> ScopedCredential {
    ScopedCredential {
        label: LABEL.into(),
    }
}

pub(super) fn grant() -> Caveats {
    Caveats {
        net: Scope::only(["service.example.test".to_owned()]),
        max_calls: CountBound::AtMost(1),
        ..Caveats::top()
    }
}

#[test]
fn only_the_exact_approved_label_and_https_target_are_eligible() {
    let dir = tempdir().unwrap();
    let (credential, grant) = (credential(), grant());
    let mut approved = approval(&credential, &grant, dir.path());
    assert!(approved.validate(LABEL).is_ok());
    assert!(approved.validate("another-service").is_err());
    for raw in [
        "http://service.example.test/ready",
        "https://other.example.test/",
        "https://identity@service.example.test/",
        "https://service.example.test/ready#fragment",
    ] {
        approved.destination = reqwest::Url::parse(raw).unwrap();
        let denial = approved.validate(LABEL).unwrap_err();
        assert!(!denial.reason.contains("example.test"));
    }
    let mut denied = grant;
    denied.net = Scope::none();
    assert!(approval(&credential, &denied, dir.path())
        .validate(LABEL)
        .is_err());
    denied.net = Scope::All;
    denied.max_calls = CountBound::AtMost(0);
    assert!(approval(&credential, &denied, dir.path())
        .validate(LABEL)
        .is_err());
    denied.max_calls = CountBound::AtMost(1);
    denied.valid_for_generation = Scope::none();
    assert!(approval(&credential, &denied, dir.path())
        .validate(LABEL)
        .is_err());
}

#[test]
fn a_different_registered_value_does_not_protect_the_requested_credential() {
    let token = SecretString::from(VALUE.to_owned());
    assert!(verify_registered(&token).is_err());
    let _other = scoped_session_disclosure(session_disclosure_filter(Some(
        "some-other-synthetic-value",
    )));
    assert!(verify_disclosure_gate().is_verified());
    assert!(verify_registered(&token).is_err());
    {
        let _exact = scoped_session_disclosure(session_disclosure_filter(Some(VALUE)));
        assert!(verify_registered(&token).is_ok());
        assert!(
            !verify_b1().is_verified(),
            "a filter alone is never isolation"
        );
    }
    assert!(verify_registered(&token).is_err());
}

#[test]
fn each_approval_names_one_exact_request_and_discloses_no_credentials() {
    let dir = tempdir().unwrap();
    let (credential, grant) = (credential(), grant());
    let mut approved = approval(&credential, &grant, dir.path());
    let id = approved.id().unwrap();
    approved.destination.set_path("/elsewhere");
    assert_ne!(id, approved.id().unwrap());
    approved.destination.set_path("/ready");
    let mut narrower = grant.clone();
    narrower.net = Scope::none();
    assert_ne!(
        id,
        approval(&credential, &narrower, dir.path()).id().unwrap()
    );

    let path = dir.path().join("broker.jsonl");
    let audit = Audit::new(&approved, id, RawContentId::from_content(LABEL.as_bytes())).unwrap();
    let intent = audit.record(Outcome::Intent).unwrap();
    let receipt = audit
        .record(Outcome::Served { intent })
        .unwrap()
        .to_string();
    let body = fs::read_to_string(&path).unwrap();
    for private in [LABEL, TARGET, VALUE, "service.example.test"] {
        assert!(!body.contains(private));
    }
    let lines = read_jsonl::<audit::Decision>(&body);
    assert_eq!(lines.len(), 2);
    assert_eq!(read_head(&path).as_deref(), Some(receipt.as_str()));
    assert!(verify_chain(&lines, Some(&receipt)).is_empty());
}

#[test]
fn refuses_to_extend_an_audit_with_missing_or_damaged_evidence() {
    let dir = tempdir().unwrap();
    let (credential, grant) = (credential(), grant());
    let approved = approval(&credential, &grant, dir.path());
    let audit = Audit::new(
        &approved,
        approved.id().unwrap(),
        RawContentId::from_content(LABEL.as_bytes()),
    )
    .unwrap();
    let path = dir.path().join("broker.jsonl");
    audit.record(Outcome::Denied).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    assert!(original.contains("denied"));
    for bad in [
        String::new(),
        original.replace("denied", "served"),
        format!("{original}malformed\n"),
        original.trim().to_owned(),
    ] {
        fs::write(&path, &bad).unwrap();
        assert!(audit.record(Outcome::Intent).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
    fs::remove_file(&path).unwrap();
    assert!(audit.record(Outcome::Intent).is_err());
    fs::write(&path, &original).unwrap();
    fs::remove_file(head_path(&path)).unwrap();
    assert!(audit.record(Outcome::Intent).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
