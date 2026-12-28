//! Consume the actual session. There is no serialized proof, global enable
//! switch, or transport supplied by a caller.

use super::{
    refuse, require, verify_disclosure_gate, verify_registered, web_fetch, ApprovedGet, Audit,
    FailClosed, Outcome, RawContentId, ScopedCredential, SecretString,
};
use crate::ocap::{redact_session_ingress, B1Floor, B1Property, Verification};
use age::secrecy::ExposeSecret as _;
use agent_bridle::{IsolatedSession, IsolationEvidence};
use reqwest::RequestBuilder;

#[cfg(all(test, target_os = "linux"))]
#[path = "session_tests.rs"]
mod tests;

/// Serve one operator-approved request. This consumes the session. A
/// successful report names only this completed transaction, and cannot
/// authorize any other action. Install the disclosure guard on the thread
/// driving this future before starting it.
///
/// # Errors
/// Refuses missing session evidence, authority, disclosure coverage, audit,
/// transport failures and any unsuccessful child. Resolution only happens
/// after authorization. The host keeps the token and response body.
pub async fn serve_approved_get(
    session: IsolatedSession,
    approved: ApprovedGet<'_>,
    resolve: impl FnOnce(&ScopedCredential) -> Option<SecretString>,
) -> Result<Verification, FailClosed> {
    serve(session, approved, resolve, Https).await
}

async fn serve(
    mut session: IsolatedSession,
    approved: ApprovedGet<'_>,
    resolve: impl FnOnce(&ScopedCredential) -> Option<SecretString>,
    transport: impl Transport,
) -> Result<Verification, FailClosed> {
    let evidence = session
        .evidence()
        .map_err(|_| refuse("no live isolated broker session"))?;
    let audit = Audit::new(&approved, evidence.fence_id().0, evidence.request_id())?;
    if let Err(error) = authorize(&evidence, &approved) {
        audit.record(Outcome::Denied)?;
        return Err(error);
    }
    // Persist the exact decision before DNS or credential lookup. If this
    // future is cancelled the unresolved intent stays visible.
    let intent = audit.record(Outcome::Intent)?;
    let result = dispatch(evidence, &approved, resolve, transport)
        .await
        .and_then(|()| {
            let status = session
                .finish()
                .map_err(|_| refuse("broker session incomplete"))?;
            if !status.success() {
                return Err(refuse("broker child failed"));
            }
            Ok(())
        });
    if let Err(error) = result {
        audit.record(Outcome::Failed { intent })?;
        return Err(error);
    }
    let receipt = audit.record(Outcome::Served { intent })?;
    Ok(Verification::Verified {
        evidence: format!(
            "One isolated, approved and filtered broker GET completed. Receipt {receipt}"
        ),
    })
}

fn authorize(
    evidence: &IsolationEvidence<'_>,
    approved: &ApprovedGet<'_>,
) -> Result<(), FailClosed> {
    evidence
        .recheck()
        .map_err(|_| refuse("inactive isolated broker session"))?;
    check_binding(evidence, approved)?;
    require(verify_disclosure_gate())
}

fn check_binding(
    evidence: &IsolationEvidence<'_>,
    approved: &ApprovedGet<'_>,
) -> Result<(), FailClosed> {
    approved.validate(evidence.capability())?;
    if evidence.request_id() != RawContentId::from_content(approved.credential.label.as_bytes()) {
        return Err(refuse("unbound broker request"));
    }
    Ok(())
}

/// The service owns the only child channel. Bridle attests the kernel
/// properties for that live child. The host supplies the exact binding,
/// grant, durable audit and value filter. Match exhaustively so adding a
/// property forces this route to account for it.
fn verify_for_dispatch(
    evidence: &IsolationEvidence<'_>,
    approved: &ApprovedGet<'_>,
    value: &SecretString,
) -> Result<(), FailClosed> {
    let registered = verify_registered(value);
    let bound = check_binding(evidence, approved).is_ok();
    let isolated = evidence.recheck().is_ok();
    let unmet = B1Property::REQUIRED
        .into_iter()
        .filter(|property| {
            use B1Property::*;
            let verified = match property {
                FilesystemConfinement
                | DirectNetworkEgressDenied
                | EnvironmentIsolation
                | InheritedHandleIsolation
                | ProcessTreeContainment
                | FailClosedEnforcement => isolated,
                MediatedEgressOnly | CredentialIsolation => isolated && bound,
                DisclosureFiltering => registered.is_ok(),
            };
            !verified
        })
        .collect();
    registered?;
    require(B1Floor { unmet }.verify_b1())
}

async fn dispatch(
    evidence: IsolationEvidence<'_>,
    approved: &ApprovedGet<'_>,
    resolve: impl FnOnce(&ScopedCredential) -> Option<SecretString>,
    transport: impl Transport,
) -> Result<(), FailClosed> {
    authorize(&evidence, approved)?;
    let prepared = transport.prepare(approved).await?;
    // OCAP-DANGER: b1-os-isolation
    // OCAP-GATE: b1-os-isolation
    authorize(&evidence, approved)?;
    let value =
        resolve(approved.credential).ok_or_else(|| refuse("scoped credential unavailable"))?;
    // OCAP-DANGER: disclosure-gate-live-path
    // OCAP-GATE: disclosure-gate-live-path
    verify_for_dispatch(&evidence, approved, &value)?;
    transport
        .send(prepared.bearer_auth(value.expose_secret()))
        .await?;

    // The task may have resumed on another thread. Filter the fixed reply
    // here and reject any change. No response bytes cross the boundary.
    verify_for_dispatch(&evidence, approved, &value)?;
    let reply = redact_session_ingress("ok");
    if reply != "ok" {
        return Err(refuse("broker response withheld"));
    }
    evidence
        .reply(reply.as_bytes())
        .map_err(|_| refuse("broker reply refused"))
}

// Only this module can select a transport. Unit tests can intercept the
// constructed request without touching the network or a real credential.
trait Transport {
    async fn prepare(&self, approved: &ApprovedGet<'_>) -> Result<RequestBuilder, FailClosed>;
    async fn send(self, request: RequestBuilder) -> Result<(), FailClosed>;
}

struct Https;

impl Transport for Https {
    async fn prepare(&self, approved: &ApprovedGet<'_>) -> Result<RequestBuilder, FailClosed> {
        web_fetch::broker::prepare(approved.grant, &approved.destination)
            .await
            .map_err(|_| refuse("broker destination unavailable"))
    }

    async fn send(self, request: RequestBuilder) -> Result<(), FailClosed> {
        match request.send().await {
            Ok(response) if response.status().is_success() => Ok(()),
            _ => Err(refuse("broker HTTPS request failed")),
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
