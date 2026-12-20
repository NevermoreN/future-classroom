//! Owned configured TLS transport and preserved isolated diagnostics. Native
//! contexts stay on one fixed SSPI thread; bounded linear frames cross its
//! mailbox. Exact configured readiness does not prove remote client trust,
//! campus reachability or a hard real-time TCP scheduling bound.
#[cfg(any(windows, test))]
use fc_ports::http::RequestToken;
#[cfg(any(windows, test))]
use std::sync::atomic::{compiler_fence, Ordering};

/// Read-only candidate owner accounting, not a kernel backlog/TCB bound or
/// evidence of an exact TCP establishment epoch. No request/user data included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TlsAcceptSnapshot {
    pub generation: u64,
    pub posts: u64,
    pub completions: u64,
    /// Actual expired-post cancellation requests (not completion proof).
    pub idle_cancellations: u64,
    /// Actual IOCP returns for those expired-post Closing operations.
    pub idle_returns: u64,
    pub capacity_rejects: u64,
    pub transfers: u64,
    pub ready_slots: usize,
    pub bound_slots: usize,
    pub native_pending: usize,
    pub owned_sockets: usize,
}

/// Negative-close scheduling reserve; never added to the original post+5s
/// deadline. This headroom needs target measurements; it is not a scheduler or
/// TCP epoch guarantee.
pub const HEADER_CLOSE_RESERVE: std::time::Duration = std::time::Duration::from_millis(25);

/// Trusted accepting listener identity, assigned before parsing any HTTP bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsListenerScope {
    LocalControl,
    Lan,
    UpdateServe,
    UpdateFetch,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LanListenerPhase {
    Disabled,
    Draining,
    Listening,
}

/// Latest deadline close in one fixed business slot. Socket close, kernel IO
/// return, Frame return and retirement remain separate observations. In
/// particular, no timestamp here claims that the peer has observed EOF/RST.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsHeaderClose {
    pub token: fc_ports::http::RequestToken,
    pub hard_deadline: std::time::Instant,
    pub alarm: std::time::Instant,
    /// Negative path begins before requesting exact IO cancellation.
    pub began_at: std::time::Instant,
    /// Entry into checked socket close (SO_LINGER setup, then closesocket),
    /// after cancellation was requested. Not a kernel completion timestamp.
    pub socket_close_began_at: Option<std::time::Instant>,
    pub socket_returned_at: Option<std::time::Instant>,
    pub failed: bool,
    pub io_pending_at_close: bool,
    pub io_returned_at: Option<std::time::Instant>,
    pub frame_pending_at_close: bool,
    pub frame_returned_at: Option<std::time::Instant>,
    pub retirement_confirmed_at: Option<std::time::Instant>,
}

/// Latest expired bare operation, identified by its original serial. The
/// completion timestamp is set only upon reading its actual IOCP packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsAcceptClose {
    pub serial: u64,
    pub hard_deadline: std::time::Instant,
    pub alarm: std::time::Instant,
    pub began_at: std::time::Instant,
    pub socket_close_began_at: Option<std::time::Instant>,
    pub socket_returned_at: Option<std::time::Instant>,
    pub failed: bool,
    pub completion_returned_at: Option<std::time::Instant>,
}

/// Fixed-size, memory-only observations, overwritten by later closes in the
/// same slot. The receiver must retain its own bounded test observations if it
/// needs a history. Counters do not discharge any physical owner's debt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TlsCloseSnapshot {
    pub generation: u64,
    pub header_begins: u64,
    pub header_socket_returns: u64,
    pub header_failures: u64,
    pub headers: [Option<TlsHeaderClose>; 4],
    pub accept: Option<TlsAcceptClose>,
}
const _: () = assert!(std::mem::size_of::<TlsCloseSnapshot>() <= 2048);

pub const CONNECTION_SLOTS: usize = 4;
pub const BUFFER_BYTES: usize = 64 * 1024;
pub const PLAINTEXT_BYTES: usize = 16 * 1024;

/// Public certificate identity, never a private key or authorization token.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CertificateThumbprint([u8; 20]);
impl CertificateThumbprint {
    pub fn parse(value: &str) -> Result<Self, TlsError> {
        if value.len() != 40 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(TlsError::InvalidInput);
        }
        let mut bytes = [0; 20];
        for (index, pair) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let digit = |b: u8| match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => unreachable!(),
            };
            bytes[index] = digit(pair[0]) * 16 + digit(pair[1]);
        }
        Ok(Self(bytes))
    }
    #[cfg(windows)]
    pub(super) fn bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsError {
    InvalidInput,
    Busy,
    Stopped,
    Native(i32),
    Cleanup(i32),
    Protocol,
    Capacity,
    Faulted,
    ThreadPanic,
    UnexpectedCompletion,
    Certificate,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))] // Native SSPI steps have no host implementation.
pub(super) enum Call {
    Handshake,
    Decrypt,
    Encrypt,
    /// Generate local close_notify on the existing context; does not delete it.
    Shutdown,
    /// Delete only this exact connection context, on its owning SSPI thread.
    Retire,
}
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))] // Native SSPI steps have no host implementation.
pub(super) enum Step {
    NeedInput,
    Handshake {
        consumed: usize,
        complete: bool,
    },
    Plaintext {
        consumed: usize,
    },
    Encrypted,
    PeerClosed,
    Shutdown {
        complete: bool,
    },
    /// Actual context deletion (or proof this exact context was already absent).
    Retired,
}

/// Exactly one allocation per connection; no Clone/Debug and no borrowed native
/// pointer crosses the thread boundary. Input/output may contain future HTTP
/// secrets and are wiped when this actual owner is finally retired.
#[cfg(any(windows, test))]
pub(super) struct Frame {
    pub token: RequestToken,
    pub call: Call,
    pub scope: TlsListenerScope,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub peer: Option<UpdatePeerIdentity>,
    pub input: [u8; BUFFER_BYTES],
    pub input_len: usize,
    pub output: [u8; BUFFER_BYTES],
    pub output_len: usize,
    pub result: Option<Result<Step, TlsError>>,
}
#[cfg(any(windows, test))]
impl Frame {
    pub fn new(token: RequestToken) -> Box<Self> {
        Box::new(Self {
            token,
            call: Call::Handshake,
            scope: TlsListenerScope::LocalControl,
            peer: None,
            input: [0; BUFFER_BYTES],
            input_len: 0,
            output: [0; BUFFER_BYTES],
            output_len: 0,
            result: None,
        })
    }
}
#[cfg(any(windows, test))]
impl Frame {
    /// Call only with the actual unique frame owner, after all native calls
    /// returned. This also erases previous connection contents before reuse.
    pub fn wipe(&mut self) {
        for byte in self.input.iter_mut().chain(self.output.iter_mut()) {
            // SAFETY: this final unique owner has no native call in flight and
            // no aliases to either byte array; volatile stores retain the wipe.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
        self.input_len = 0;
        self.output_len = 0;
    }
}
#[cfg(any(windows, test))]
impl Drop for Frame {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[cfg(any(windows, test))]
pub(super) struct CredentialConfiguration {
    pub thumbprint: CertificateThumbprint,
    pub host: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdatePeerIdentity {
    pub address: std::net::Ipv4Addr,
    /// SHA-256 of the exact DER certificate, authenticated by the school group.
    pub certificate_sha256: [u8; 32],
}

#[cfg(any(windows, test))]
pub(super) trait Driver {
    fn configure_update(
        &mut self,
        _configuration: Option<CredentialConfiguration>,
    ) -> Result<(), TlsError> {
        Ok(())
    }
    fn configure_lan(
        &mut self,
        _configuration: Option<CredentialConfiguration>,
    ) -> Result<(), TlsError> {
        Ok(())
    }
    fn call(&mut self, frame: &mut Frame) -> Result<Step, TlsError>;
    fn close(&mut self) -> Result<(), TlsError> {
        Ok(())
    }
}
pub mod certificate_provision;
pub mod certificate_query;
#[cfg(windows)]
mod certificate_selection;
#[cfg(windows)]
mod credentials;

/// Validate the selected CurrentUser server certificate before changing the
/// live listener. The native owner repeats the check when binding.
#[cfg(windows)]
pub fn verify_listener_certificate(
    certificate: fc_domain::https_settings::HttpsCertificateRef,
    host: &str,
) -> Result<(), ConfiguredTlsError> {
    let thumbprint = CertificateThumbprint::parse(&certificate.to_hex())
        .map_err(|_| ConfiguredTlsError::InvalidConfiguration)?;
    credentials::verify_configured_host(thumbprint, host)
        .map_err(|_| ConfiguredTlsError::Certificate)
}
#[cfg(any(windows, test))]
mod http_date;
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::update_client::{UpdateTlsCall, UpdateTlsCompletion, UpdateTlsStep};
#[cfg(windows)]
pub use native::{TlsHttpEvent, TlsHttpHost};
#[cfg(windows)]
mod schannel;
#[cfg(any(windows, test))]
mod worker;

#[cfg(any(windows, test))]
fn validate_marker(marker: &str) -> Result<(), TlsError> {
    let nonce = marker
        .strip_prefix("FutureClassroom-Test-TLS-")
        .ok_or(TlsError::InvalidInput)?;
    if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(TlsError::InvalidInput);
    }
    Ok(())
}

/// Explicit finite loopback diagnostic. Never called by ordinary startup.
/// The certificate is selected read-only from the current user's MY store;
/// certificate provisioning and cleanup belong to the external probe runner.
#[cfg(windows)]
pub fn probe(thumbprint: &str, marker: &str) -> Result<(), String> {
    validate_marker(marker).map_err(|e| format!("TLS probe marker: {e:?}"))?;
    let thumbprint = CertificateThumbprint::parse(thumbprint)
        .map_err(|e| format!("TLS probe certificate identity: {e:?}"))?;
    native::run(thumbprint, marker)
}

/// Sanitized startup result for an explicitly configured production listener.
/// Native includes socket/bind/listen failure; no provider/path detail is exposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfiguredTlsError {
    InvalidConfiguration,
    MissingSourceNetworks,
    UnsupportedAddress,
    AmbiguousAddress,
    AddressUnavailable,
    Certificate,
    Busy,
    Native,
    Cleanup,
}

/// Read the exact public DER fingerprint for authenticated update discovery.
/// This neither exports a private key nor changes any browser trust store.
#[cfg(windows)]
pub fn certificate_der_sha256(thumbprint: CertificateThumbprint) -> Result<[u8; 32], TlsError> {
    use sha2::{Digest, Sha256};
    let mut selected =
        certificate_selection::SelectedCertificate::open().map_err(|_| TlsError::Certificate)?;
    let result = (|| {
        if !selected
            .find(thumbprint)
            .map_err(|_| TlsError::Certificate)?
        {
            return Err(TlsError::Certificate);
        }
        // SAFETY: bounded encoded certificate belongs to the selected context.
        let certificate = unsafe { &*selected.certificate() };
        if certificate.cbCertEncoded == 0
            || certificate.cbCertEncoded > 65536
            || certificate.pbCertEncoded.is_null()
        {
            return Err(TlsError::Certificate);
        }
        let bytes = unsafe {
            std::slice::from_raw_parts(
                certificate.pbCertEncoded,
                certificate.cbCertEncoded as usize,
            )
        };
        Ok(Sha256::digest(bytes).into())
    })();
    selected.close(true)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostic_marker_cannot_inject_http_or_control_output() {
        let marker = "FutureClassroom-Test-TLS-0123456789abcdef0123456789abcdef";
        assert_eq!(validate_marker(marker), Ok(()));
        for bad in [
            "",
            "FutureClassroom-Test-TLS-a",
            "FutureClassroom-Test-TLS-0123456789abcdef0123456789abcdeg",
            "FutureClassroom-Test-TLS-0123456789abcdef0123456789abcde/",
            "FutureClassroom-Test-TLS-0123456789abcdef0123456789abcde\n",
            "FutureClassroom-Test-TLS-0123456789abcdef0123456789abcdef\r\n",
        ] {
            assert_eq!(validate_marker(bad), Err(TlsError::InvalidInput));
        }
    }
    #[test]
    fn certificate_identity_is_exact_ascii_hex_without_aliases() {
        let a = CertificateThumbprint::parse("aBcD0123456789abcdef0123456789abcdef0123").unwrap();
        assert!(
            a == CertificateThumbprint::parse("abcd0123456789abcdef0123456789abcdef0123").unwrap()
        );
        for bad in [
            "",
            "00",
            " abcd0123456789abcdef0123456789abcdef0123",
            "abcd0123456789abcdef0123456789abcdef01234g",
            "ａｂｃｄ0123456789abcdef0123456789abcdef012345",
        ] {
            assert!(CertificateThumbprint::parse(bad).is_err());
        }
    }
}
