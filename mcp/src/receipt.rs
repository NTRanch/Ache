//! The ache decision-receipt extension: `ai.qompass/ache-receipt`,
//! revision `"1"`.
//!
//! The estate's receipt convention (the phlowgard receipt
//! extension is the pattern of record), minted for ache under the
//! discipline the MCP extensions audit recorded (negotiation-only,
//! an `ai.qompass/<name>` identifier, a `revision` string from day
//! one, graceful fallback to core behaviour). The full
//! specification an independent implementer can build against is
//! `docs/ACHE-RECEIPT-EXTENSION.md`.
//!
//! Plain words: when a client negotiates this extension and the
//! operator has configured a receipt signer, every gate decision
//! ache makes on an actuation-bearing call — allow or deny —
//! carries a signed receipt stating what was actuated, the
//! parameters as authorised (the values actually sent, post-clamp),
//! the arm state the actuation executed under, and the issue time.
//! The call's arguments themselves never appear: an action digest
//! (SHA-256 over the canonical `{tool, arguments}`) binds the
//! receipt to them without leaking them, so a receipt is safe to
//! forward and a third party holding the signer's public keys can
//! verify it without trusting the session transcript.
//!
//! When the extension is not negotiated — or no signer is
//! configured — nothing here runs: no receipts, no errors, no
//! changed shapes. The extension is a carriage, never a gate: it
//! cannot allow, deny, or alter any call, and it never actuates.

use std::path::Path;

use ed25519_dalek::{Signer as _, SigningKey as EdSigningKey, VerifyingKey as EdVerifyingKey};
use ml_dsa::{
    Keypair as _, MlDsa65, Signature as MlDsaSignature, SigningKey as MlSigningKey, Verifier as _,
    VerifyingKey as MlVerifyingKey,
};
use rmcp::model::{ClientCapabilities, ExtensionCapabilities};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The extension identifier, advertised in the server's
/// capabilities and requested in the client's.
pub const EXTENSION_ID: &str = "ai.qompass/ache-receipt";

/// The extension revision this build speaks. Negotiation accepts
/// a client that names this revision or none; anything else is
/// not negotiated and the session runs core behaviour.
pub const EXTENSION_REVISION: &str = "1";

/// The environment variable naming the operator's receipt key
/// file. The key material lives in that file, never in the TOML
/// config (the config surface carries no credentials, by the
/// server's standing law).
pub const KEY_FILE_ENV: &str = "ACHE_RECEIPT_KEY_FILE";

/// The receipt's `decider`: the component that made the decision
/// the receipt attests. Ache's gate is one component, so the value
/// is the server's own name on every receipt.
const DECIDER: &str = "ache";

/// Whether this request negotiated the receipt extension: the
/// client named the extension in the client capabilities its
/// request carried, with this revision or none. Absence is not an
/// error — it is the ordinary core session.
pub fn negotiated(client_capabilities: &ClientCapabilities) -> bool {
    let Some(extensions) = &client_capabilities.extensions else {
        return false;
    };
    let Some(declared) = extensions.get(EXTENSION_ID) else {
        return false;
    };
    match declared.get("revision") {
        None => true,
        Some(revision) => revision.as_str() == Some(EXTENSION_REVISION),
    }
}

/// The extension advertisement for the server's capabilities:
/// the extension id mapped to its revision object. Advertised
/// only when a signer is configured — advertising an extension
/// the server cannot honour would be a false claim.
pub fn advertised_extensions() -> ExtensionCapabilities {
    let mut extensions = ExtensionCapabilities::new();
    let mut declaration = Map::new();
    declaration.insert(
        "revision".to_string(),
        Value::String(EXTENSION_REVISION.to_string()),
    );
    extensions.insert(EXTENSION_ID.to_string(), declaration);
    extensions
}

/// The action digest: SHA-256 over the canonical action — the
/// tool name and the call arguments as a compact JSON object, in
/// that field order. Binds a receipt to the exact request without
/// carrying the request.
pub fn action_digest(tool: &str, arguments: &Value) -> String {
    let canonical = json!({ "tool": tool, "arguments": arguments });
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string().as_bytes());
    hex_encode(&hasher.finalize())
}

/// One gate decision, recorded where the decision is made and
/// carried to the dispatch boundary, where it is issued as a
/// receipt if the session negotiated one. A draft is evidence
/// about a decision, never an input to one.
#[derive(Debug, Clone)]
pub struct ReceiptDraft {
    /// `"allow"` or `"deny"`.
    pub decision: &'static str,
    /// The deciding layer: `"decide"` for the output gate,
    /// `"arm"` for the arm precondition.
    pub gate: &'static str,
    /// The tool the decision was made for.
    pub tool: String,
    /// [`action_digest`] over the call as requested.
    pub action_digest: String,
    /// Allow: the effective values actually sent. Deny: null —
    /// a denied actuation authorised nothing.
    pub authorised: Value,
    /// Deny: the refusal's error code (e.g. `"over_ceiling"`).
    /// Allow: null.
    pub refusal: Value,
    /// The arm state the actuation executed under (allow), or
    /// the arm state at the refusal (deny).
    pub armed: bool,
}

impl ReceiptDraft {
    /// A gate allow: `authorised` is the effective parameter set
    /// the gate sent (post-clamp), `armed` the state it ran under.
    pub fn allow(
        gate: &'static str,
        tool: &str,
        arguments: &Value,
        authorised: Value,
        armed: bool,
    ) -> ReceiptDraft {
        ReceiptDraft {
            decision: "allow",
            gate,
            tool: tool.to_string(),
            action_digest: action_digest(tool, arguments),
            authorised,
            refusal: Value::Null,
            armed,
        }
    }

    /// A gate deny: `code` is the refusal's error code; nothing
    /// was authorised, and `armed` records the state at refusal.
    pub fn deny(
        gate: &'static str,
        tool: &str,
        arguments: &Value,
        code: &str,
        armed: bool,
    ) -> ReceiptDraft {
        ReceiptDraft {
            decision: "deny",
            gate,
            tool: tool.to_string(),
            action_digest: action_digest(tool, arguments),
            authorised: Value::Null,
            refusal: Value::String(code.to_string()),
            armed,
        }
    }
}

/// The signer's public keys, as a verifier needs them: both
/// verifying keys in hex, plus the fingerprint a receipt's
/// `signer` field carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptVerifyingKeys {
    /// Ed25519 verifying key, hex (32 bytes).
    pub ed25519: String,
    /// ML-DSA-65 verifying key, hex (1952 bytes).
    pub mldsa65: String,
    /// SHA-256 over `ed25519_pk || mldsa65_pk`, hex: the short
    /// name a receipt's `signer` field carries.
    pub fingerprint: String,
}

/// The receipt signer: the operator-side key pair every receipt
/// is signed under. Configured by the operator (a key file named
/// in the environment), never by the client being gated.
///
/// Signatures follow the estate's hybrid pattern: Ed25519 signs
/// the canonical receipt, and ML-DSA-65 signs
/// `canonical || ed25519_signature`, so an attacker must break
/// both. Both signature schemes are deterministic, so the same
/// decision at the same second under the same keys always
/// produces the identical receipt.
pub struct ReceiptIssuer {
    ed: EdSigningKey,
    pq: MlSigningKey<MlDsa65>,
    keys: ReceiptVerifyingKeys,
}

impl ReceiptIssuer {
    /// Build a signer from the two 32-byte seeds (the Ed25519
    /// secret seed and the ML-DSA-65 key seed).
    pub fn from_seeds(ed_seed: &[u8; 32], pq_seed: &[u8; 32]) -> ReceiptIssuer {
        let ed = EdSigningKey::from_bytes(ed_seed);
        let pq = MlSigningKey::<MlDsa65>::from_seed(&ml_dsa::Seed::from(*pq_seed));
        let ed_pk = ed.verifying_key().to_bytes();
        let pq_pk = pq.verifying_key().encode();
        let mut hasher = Sha256::new();
        hasher.update(ed_pk);
        hasher.update(pq_pk.as_slice());
        let keys = ReceiptVerifyingKeys {
            ed25519: hex_encode(&ed_pk),
            mldsa65: hex_encode(pq_pk.as_slice()),
            fingerprint: hex_encode(&hasher.finalize()),
        };
        ReceiptIssuer { ed, pq, keys }
    }

    /// Load a signer from the operator's key file: a JSON object
    /// `{"ed25519_seed": "<64 hex>", "mldsa65_seed": "<64 hex>"}`.
    /// A missing file, malformed JSON, or a wrong-length seed is
    /// an error — a configured-but-broken signer is a startup
    /// failure, never a silent disable (the estate's operator
    /// configuration rule).
    pub fn from_key_file(path: &Path) -> Result<ReceiptIssuer, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("receipt key file {}: {err}", path.display()))?;
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|err| format!("receipt key file {}: {err}", path.display()))?;
        let seed = |field: &str| -> Result<[u8; 32], String> {
            let raw = parsed
                .get(field)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("receipt key file: {field} is missing or not a string"))?;
            let bytes = hex_decode(raw)
                .filter(|bytes| bytes.len() == 32)
                .ok_or_else(|| format!("receipt key file: {field} is not 32 bytes of hex"))?;
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes);
            Ok(seed)
        };
        Ok(ReceiptIssuer::from_seeds(
            &seed("ed25519_seed")?,
            &seed("mldsa65_seed")?,
        ))
    }

    // `#[allow(dead_code)]`: dead in the plain lib target only —
    // the in-crate callers are the receipt battery. The method is
    // half of the extension's shipped verification surface: a
    // third-party verifier takes these keys and calls
    // `verify_receipt` (docs/ACHE-RECEIPT-EXTENSION.md §9).
    /// The public keys receipts under this signer verify against.
    #[allow(dead_code)]
    pub fn verifying_keys(&self) -> &ReceiptVerifyingKeys {
        &self.keys
    }

    /// Issue the receipt for one recorded gate decision.
    /// `issued_at` is the issue time in Unix seconds. The
    /// returned value is the complete receipt: the canonical
    /// fields plus both signatures.
    pub fn issue(&self, draft: &ReceiptDraft, issued_at: u64) -> Value {
        let canonical = canonical_receipt(draft, issued_at, &self.keys.fingerprint);
        let canonical_bytes = canonical.to_string().into_bytes();
        let ed_signature = self.ed.sign(&canonical_bytes);
        let mut pq_message = canonical_bytes.clone();
        pq_message.extend_from_slice(&ed_signature.to_bytes());
        let pq_signature = self.pq.sign(&pq_message);
        let mut receipt = canonical;
        let fields = receipt
            .as_object_mut()
            .expect("the canonical receipt is an object");
        fields.insert(
            "signature_ed25519".to_string(),
            Value::String(hex_encode(&ed_signature.to_bytes())),
        );
        fields.insert(
            "signature_mldsa65".to_string(),
            Value::String(hex_encode(&pq_signature.encode())),
        );
        receipt
    }
}

/// The receipt's canonical form: every field except the two
/// signatures, in the one field order the signatures cover.
/// Verification rebuilds exactly this value from a presented
/// receipt and re-checks both signatures over it, so any edit to
/// any covered field — decision, authorised values, arm state,
/// timestamp, signer — fails verification.
fn canonical_receipt(draft: &ReceiptDraft, issued_at: u64, signer_fingerprint: &str) -> Value {
    json!({
        "extension": EXTENSION_ID,
        "revision": EXTENSION_REVISION,
        "decision": draft.decision,
        "decider": DECIDER,
        "gate": draft.gate,
        "tool": draft.tool.as_str(),
        "action_digest": draft.action_digest,
        "authorised": draft.authorised,
        "refusal": draft.refusal,
        "armed": draft.armed,
        "issued_at": issued_at,
        "signer": signer_fingerprint,
    })
}

/// Rebuild the canonical form from a presented receipt: the
/// covered fields, in canonical order, signatures excluded.
/// Extra fields a receipt carries are not covered and are
/// dropped here — they cannot smuggle meaning past the signature.
//
// `#[allow(dead_code)]`: the sole caller is `verify_receipt`,
// the public verifier entry point below — dead in the plain
// lib target for the same reason it is.
#[allow(dead_code)]
fn canonical_of(receipt: &Value) -> Option<Value> {
    let field = |name: &str| receipt.get(name).cloned();
    Some(json!({
        "extension": field("extension")?,
        "revision": field("revision")?,
        "decision": field("decision")?,
        "decider": field("decider")?,
        "gate": field("gate")?,
        "tool": field("tool")?,
        "action_digest": field("action_digest")?,
        "authorised": field("authorised")?,
        "refusal": field("refusal")?,
        "armed": field("armed")?,
        "issued_at": field("issued_at")?,
        "signer": field("signer")?,
    }))
}

/// Verify a receipt against the signer's public keys. This is
/// the third-party check: it needs nothing from the session —
/// no transcript, no log, no trust in the presenter. Returns
/// `false` for a malformed receipt, a receipt naming another
/// signer, or either signature failing.
//
// `#[allow(dead_code)]`: dead in the plain lib target only —
// the in-crate callers are the receipt battery. This is the
// extension's shipped third-party verification entry point
// (docs/ACHE-RECEIPT-EXTENSION.md §9); its callers live
// outside this crate by design.
#[allow(dead_code)]
pub fn verify_receipt(receipt: &Value, keys: &ReceiptVerifyingKeys) -> bool {
    if receipt.get("signer").and_then(Value::as_str) != Some(keys.fingerprint.as_str()) {
        return false;
    }
    let Some(canonical) = canonical_of(receipt) else {
        return false;
    };
    let canonical_bytes = canonical.to_string().into_bytes();
    let Some(ed_signature_bytes) = receipt
        .get("signature_ed25519")
        .and_then(Value::as_str)
        .and_then(hex_decode)
    else {
        return false;
    };
    let Ok(ed_signature) = ed25519_dalek::Signature::try_from(ed_signature_bytes.as_slice()) else {
        return false;
    };
    let Some(ed_pk) = hex_decode(&keys.ed25519)
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .and_then(|bytes| EdVerifyingKey::from_bytes(&bytes).ok())
    else {
        return false;
    };
    if ed_pk
        .verify_strict(&canonical_bytes, &ed_signature)
        .is_err()
    {
        return false;
    }
    let Some(pq_signature_bytes) = receipt
        .get("signature_mldsa65")
        .and_then(Value::as_str)
        .and_then(hex_decode)
    else {
        return false;
    };
    let Ok(pq_signature) = MlDsaSignature::<MlDsa65>::try_from(pq_signature_bytes.as_slice())
    else {
        return false;
    };
    let Some(pq_pk_bytes) = hex_decode(&keys.mldsa65) else {
        return false;
    };
    let Ok(pq_pk) = ml_dsa::EncodedVerifyingKey::<MlDsa65>::try_from(pq_pk_bytes.as_slice()) else {
        return false;
    };
    let pq_verifying_key = MlVerifyingKey::<MlDsa65>::decode(&pq_pk);
    let mut pq_message = canonical_bytes;
    pq_message.extend_from_slice(&ed_signature_bytes);
    pq_verifying_key.verify(&pq_message, &pq_signature).is_ok()
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let hi = char::from(bytes[index]).to_digit(16)?;
        let lo = char::from(bytes[index + 1]).to_digit(16)?;
        out.push(u8::try_from(hi * 16 + lo).ok()?);
        index += 2;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issuer() -> ReceiptIssuer {
        ReceiptIssuer::from_seeds(&[7u8; 32], &[9u8; 32])
    }

    fn allow_draft() -> ReceiptDraft {
        ReceiptDraft::allow(
            "decide",
            "lovense_function",
            &json!({"feature": "Vibrate", "strength": 12}),
            json!({"feature": "Vibrate", "strength": 12, "time_sec": 5, "device": null}),
            true,
        )
    }

    #[test]
    fn an_issued_receipt_verifies_against_the_signers_keys() {
        let issuer = issuer();
        let receipt = issuer.issue(&allow_draft(), 1_700_000_000);
        assert!(verify_receipt(&receipt, issuer.verifying_keys()));
        assert_eq!(receipt["decision"], "allow");
        assert_eq!(receipt["decider"], "ache");
        assert_eq!(receipt["gate"], "decide");
        assert_eq!(receipt["tool"], "lovense_function");
        assert_eq!(receipt["armed"], true);
        assert_eq!(receipt["refusal"], Value::Null);
    }

    #[test]
    fn a_deny_receipt_attests_the_refusal_and_nothing_authorised() {
        let issuer = issuer();
        let draft = ReceiptDraft::deny(
            "decide",
            "lovense_function",
            &json!({"feature": "Vibrate", "strength": 30}),
            "over_ceiling",
            true,
        );
        let receipt = issuer.issue(&draft, 1_700_000_000);
        assert!(verify_receipt(&receipt, issuer.verifying_keys()));
        assert_eq!(receipt["decision"], "deny");
        assert_eq!(receipt["refusal"], "over_ceiling");
        assert_eq!(receipt["authorised"], Value::Null);
    }

    #[test]
    fn tampering_with_any_covered_field_fails_verification() {
        let issuer = issuer();
        let receipt = issuer.issue(&allow_draft(), 1_700_000_000);
        for field in [
            "decision",
            "gate",
            "tool",
            "action_digest",
            "authorised",
            "armed",
            "issued_at",
        ] {
            let mut tampered = receipt.clone();
            tampered[field] = json!("tampered");
            assert!(
                !verify_receipt(&tampered, issuer.verifying_keys()),
                "tampered {field} must not verify"
            );
        }
    }

    #[test]
    fn a_receipt_does_not_verify_under_another_signer() {
        let issuer = issuer();
        let other = ReceiptIssuer::from_seeds(&[3u8; 32], &[4u8; 32]);
        let receipt = issuer.issue(&allow_draft(), 1_700_000_000);
        assert!(!verify_receipt(&receipt, other.verifying_keys()));
    }

    #[test]
    fn issuance_is_deterministic_for_the_same_decision_and_second() {
        let issuer = issuer();
        let first = issuer.issue(&allow_draft(), 1_700_000_000);
        let second = issuer.issue(&allow_draft(), 1_700_000_000);
        assert_eq!(first, second);
    }

    #[test]
    fn the_action_digest_binds_tool_and_arguments() {
        let a = action_digest("lovense_function", &json!({"strength": 1}));
        let b = action_digest("lovense_function", &json!({"strength": 2}));
        let c = action_digest("lovense_pattern", &json!({"strength": 1}));
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn negotiation_requires_the_extension_at_a_known_revision() {
        let mut capabilities = ClientCapabilities::default();
        assert!(!negotiated(&capabilities));
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(EXTENSION_ID.to_string(), Map::new());
        capabilities.extensions = Some(extensions.clone());
        assert!(negotiated(&capabilities), "no revision named = revision 1");
        let mut declared = Map::new();
        declared.insert(
            "revision".to_string(),
            Value::String(EXTENSION_REVISION.to_string()),
        );
        extensions.insert(EXTENSION_ID.to_string(), declared);
        capabilities.extensions = Some(extensions.clone());
        assert!(negotiated(&capabilities));
        let mut declared = Map::new();
        declared.insert("revision".to_string(), Value::String("99".to_string()));
        extensions.insert(EXTENSION_ID.to_string(), declared);
        capabilities.extensions = Some(extensions);
        assert!(
            !negotiated(&capabilities),
            "an unknown revision is not negotiated"
        );
    }

    #[test]
    fn a_key_file_with_a_short_seed_is_refused() {
        let dir = std::env::temp_dir().join(format!("ache-receipt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("keys.json");
        std::fs::write(
            &path,
            json!({"ed25519_seed": "abcd", "mldsa65_seed": "00".repeat(32)}).to_string(),
        )
        .expect("write key file");
        let error = ReceiptIssuer::from_key_file(&path)
            .err()
            .expect("must refuse");
        assert!(
            error.contains("ed25519_seed"),
            "error names the field: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
