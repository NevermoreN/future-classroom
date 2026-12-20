//! Process-local page login and historical pairing/session ownership. All
//! critical sections contain bounded metadata only, never SQL/KDF/native work.
//! Direct pages verify the existing account password. Historical pairing still
//! requires exact local approval and the original polling secret.
use super::*;
mod profile_content;
mod runtime;
use fc_runtime::{
    authority::AuthoritySnapshot,
    health::{GateError, Health},
};
use fc_security::web::{
    page::{PageKey, PageToken},
    PairingCode, SecretText, SecretVerifier, WebSecret,
};
#[cfg(windows)]
pub(crate) use runtime::WebRuntimeReservation;

pub const PAIR_WINDOW_MILLIS: u64 = 120_000;
pub const MAX_PAIR_REQUESTS: usize = 8;
pub const MAX_WEB_DEVICES: usize = 64;
const MAX_REVOKED_PAGES: usize = 4096;
pub const WEB_SESSION_MILLIS: u64 = 28_800_000;
const PAIR_ATTEMPTS: u32 = 10;
const COOKIE_NAME: &str = "__Host-FutureClassroom";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebServiceError {
    Disabled,
    Denied,
    Busy,
    RateLimited,
    Capacity,
    Invalid,
    Unavailable,
    Overflow,
}
type WebResult<T> = std::result::Result<T, WebServiceError>;

impl Backend {
    pub(crate) fn account_ticket(&self) -> Result<WebSecret> {
        WebSecret::generate(&mut PlatformRandom).map_err(|_| BackendError::CryptoUnavailable)
    }
    pub(crate) fn issue_for_web_account(
        &self,
        lease: SessionLease,
    ) -> Result<fc_ports::command_window::IssuedCommand> {
        let state = self.state()?;
        let (actor, _) = self.actor(&state, lease, SessionPurpose::Manage)?;
        self.issue_for_owner(
            fc_ports::command_window::CommandFamily::Identity,
            fc_ports::command_window::CommandOwner::authenticated(&actor),
        )
    }
    pub fn issue_for_web_admin(
        &self,
        lease: SessionLease,
        family: fc_ports::command_window::CommandFamily,
    ) -> Result<fc_ports::command_window::IssuedCommand> {
        use fc_ports::command_window::{CommandFamily, CommandOwner};
        if !matches!(
            family,
            CommandFamily::Identity
                | CommandFamily::Display
                | CommandFamily::Schedule
                | CommandFamily::Calendar
                | CommandFamily::Profiles
                | CommandFamily::ProfileContent
                | CommandFamily::Voice
                | CommandFamily::HttpsSettings
                | CommandFamily::Autostart
        ) {
            return Err(BackendError::InvalidInput);
        }
        let state = self.state()?;
        let (actor, _) = self.actor(&state, lease, SessionPurpose::Manage)?;
        state
            .authorize_management(&actor, self.clock.now())
            .map_err(|error| BackendError::Identity(IdentityRepositoryError::Domain(error)))?;
        self.issue_for_owner(family, CommandOwner::authenticated(&actor))
    }
    pub fn initialize_web_page(
        &mut self,
        options: Initialize,
        password: Password,
        service: &WebService,
    ) -> Result<(PageToken, RecoveryCode)> {
        if !service.local_control || !self.web.same_instance(service) {
            return Err(BackendError::InvalidInput);
        }
        if self.state()?.installation.is_some() {
            return Err(BackendError::Identity(IdentityRepositoryError::Domain(
                IdentityError::AlreadyInitialized,
            )));
        }
        let login = options.login_name.clone();
        let recovery = self.initialize(options, password)?;
        let state = self.state()?;
        let account = state
            .account_by_login(&login)
            .map_err(|_| BackendError::InvalidCredentials)?;
        let page = service
            .issue_page(account)
            .map_err(|_| BackendError::Closed)?;
        Ok((page, recovery))
    }
    /// Reuses the credential reservation/verification path; no pairing approval
    /// and no local workbench unlock is involved in a browser page login.
    pub fn login_web_page(
        &mut self,
        login: &str,
        password: Password,
        service: &WebService,
    ) -> Result<PageToken> {
        if !self.web.same_instance(service) {
            return Err(BackendError::InvalidInput);
        }
        let state = self.state()?;
        let id = state
            .account_by_login(login)
            .map_err(|_| BackendError::InvalidCredentials)?
            .principal
            .id;
        let admission = self.admission(id, CredentialKind::Password)?;
        let record = match self.codec.decode_password(
            id,
            admission.credential_version,
            &admission.protected_record,
        ) {
            Ok(record) => record,
            Err(_) => {
                let _ = self.finish(admission.reservation, Verification::CorruptRecord);
                return Err(BackendError::CorruptCredential);
            }
        };
        let verified = self
            .crypto
            .verify_password(&password, &record)
            .map_err(|_| BackendError::CryptoUnavailable)?;
        let completion = self.finish(
            admission.reservation,
            if verified {
                Verification::Verified
            } else {
                Verification::Rejected
            },
        )?;
        let state = self.state()?;
        self.authenticated(completion, &state, id)?;
        let account = state
            .account(id)
            .map_err(|_| BackendError::InvalidCredentials)?;
        service.issue_page(account).map_err(|error| match error {
            WebServiceError::Denied => BackendError::InvalidCredentials,
            _ => BackendError::Closed,
        })
    }
    pub fn change_web_page_password(
        &mut self,
        lease: SessionLease,
        old: Password,
        new: Password,
        service: &WebService,
    ) -> Result<PageToken> {
        if !self.web.same_instance(service) {
            return Err(BackendError::InvalidInput);
        }
        let state = self.state()?;
        let (actor, _) = self.actor(&state, lease, SessionPurpose::ChangeInitialPassword)?;
        let issued = self.issue_for_owner(
            fc_ports::command_window::CommandFamily::Identity,
            fc_ports::command_window::CommandOwner::authenticated(&actor),
        )?;
        self.begin_command_scope(issued)?
            .change_password(lease, old, new)?;
        let state = self.state()?;
        let account = state
            .account(actor.principal_id)
            .map_err(|_| BackendError::InvalidCredentials)?;
        service
            .issue_page(account)
            .map_err(|_| BackendError::Closed)
    }
    pub fn logout_web_page(&mut self, lease: SessionLease) -> Result<()> {
        let state = self.state()?;
        let (actor, _) = self.actor(&state, lease, SessionPurpose::ChangeInitialPassword)?;
        let issued = self.issue_for_owner(
            fc_ports::command_window::CommandFamily::Identity,
            fc_ports::command_window::CommandOwner::authenticated(&actor),
        )?;
        let mut scoped = self.begin_command_scope(issued)?;
        let state = scoped.state()?;
        let (actor, generation) =
            scoped.actor(&state, lease, SessionPurpose::ChangeInitialPassword)?;
        let request = scoped.request(
            &state,
            IdentityCommand::LogoutAccount {
                id: actor.principal_id,
                expected_auth_epoch: actor.auth_epoch,
            },
        )?;
        let mut repository =
            scoped.guarded(lease, generation, SessionPurpose::ChangeInitialPassword);
        let transition = fc_application::identity::execute_identity(
            &mut repository,
            scoped.clock.as_ref(),
            Some(&actor),
            request,
        )?;
        scoped.apply(&transition)?;
        Ok(())
    }
}

pub struct PairingWindow {
    pub id: u64,
    pub code: PairingCode,
    pub expires_in_millis: u64,
}
pub struct PairingReceipt {
    pub request_id: u64,
    pub poll_secret: WebSecret,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingReview {
    pub request_id: u64,
    pub identity_revision: Revision,
    pub principal_id: PrincipalId,
    pub login_name: String,
    pub display_name: String,
    pub device_name: String,
    pub role: Role,
    pub assignments: Vec<TeachingAssignment>,
    pub current_class: Option<ClassId>,
    pub approved: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebDevice {
    pub device_id: u64,
    pub principal_id: PrincipalId,
    pub device_name: String,
}
/// Non-secret pairing-window metadata. The short code is disclosed only by
/// begin_pairing, never by management reads or Debug output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowStatus {
    pub id: u64,
    pub remaining_millis: u64,
    pub code_available: bool,
}
/// One coherent, non-secret view for the exact local global administrator.
#[derive(Clone, Debug)]
pub struct ManagementSnapshot {
    pub enabled: bool,
    pub window: Option<WindowStatus>,
    pub pending: Vec<PairingReview>,
    pub devices: Vec<WebDevice>,
}
pub struct IssuedWebSession {
    pub cookie: WebSecret,
    pub csrf: SecretText,
    pub device: WebDevice,
}
pub enum PairingPoll {
    Pending,
    Granted(IssuedWebSession),
}
pub struct AuthenticatedWeb {
    lease: SessionLease,
    pub csrf: SecretText,
    pub account: UserAccount,
    pub assignments: Vec<TeachingAssignment>,
    pub current_class: Option<ClassId>,
}
impl AuthenticatedWeb {
    pub fn lease(&self) -> SessionLease {
        self.lease
    }
}
struct Window {
    id: u64,
    approver: SessionLease,
    local_generation: u64,
    deadline: u64,
    code: Option<PairingCode>,
}
#[derive(Clone, PartialEq, Eq)]
struct Target {
    account: UserAccount,
    authority: AuthorityContext,
    current_class: Option<ClassId>,
}
struct Request {
    id: u64,
    window: u64,
    target: PrincipalId,
    device_name: String,
    verifier: SecretVerifier,
    next_poll: u64,
    approved: Option<Target>,
}
struct Device {
    cookie: SecretVerifier,
    csrf: WebSecret,
    lease: SessionLease,
    name: String,
}
struct PageSession {
    verifier: SecretVerifier,
    lease: SessionLease,
    last_used: u64,
}
struct RevokedPage {
    verifier: SecretVerifier,
    principal: PrincipalId,
    epoch: AuthEpoch,
}
#[derive(Default)]
struct State {
    page_key: Option<PageKey>,
    pages: Vec<PageSession>,
    revoked_pages: Vec<RevokedPage>,
    enabled: bool,
    sequence: u64,
    last_tick: Option<u64>,
    attempt_start: u64,
    attempts: u32,
    window: Option<Window>,
    requests: Vec<Request>,
    devices: Vec<Device>,
}
impl State {
    fn next(&mut self) -> WebResult<u64> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(WebServiceError::Overflow)?;
        Ok(self.sequence)
    }
    fn clear_pairing(&mut self) {
        self.window = None;
        self.requests.clear();
    }
    fn clear_pages(&mut self) {
        self.pages.clear();
        self.revoked_pages.clear();
        self.page_key = None;
    }
    fn tick(&mut self, tick: u64) -> WebResult<()> {
        if self.last_tick.is_some_and(|last| tick < last) {
            self.enabled = false;
            self.clear_pairing();
            self.devices.clear();
            self.clear_pages();
            return Err(WebServiceError::Denied);
        }
        self.last_tick = Some(tick);
        if self.window.as_ref().is_some_and(|w| tick >= w.deadline) {
            self.clear_pairing();
        }
        Ok(())
    }
}
struct Inner {
    state: Mutex<State>,
    configuration_edit: AtomicBool,
    runtime_claim: AtomicU64,
    runtime_ready: AtomicBool,
    runtime_stopping: AtomicBool,
    runtime_epoch: AtomicU64,
    runtime_native_generation: AtomicU64,
    local_control_ready: AtomicBool,
    ledger: Arc<Mutex<Ledger>>,
    control: SessionControl,
    authority: fc_runtime::authority::AuthorityReader<IdentityState>,
    clock: Arc<dyn Clock + Send + Sync>,
    monotonic: Arc<dyn MonotonicClock + Send + Sync>,
}
// The last writer-held guard, not cancellation or UI return, releases the
// configuration slot. No mutex is held across writer evaluation/COMMIT.
struct ConfigurationLease {
    inner: Arc<Inner>,
    active: AtomicBool,
}
impl Drop for ConfigurationLease {
    fn drop(&mut self) {
        self.inner
            .configuration_edit
            .store(false, Ordering::Release);
    }
}
pub(super) struct ConfigurationEdit {
    lease: Arc<ConfigurationLease>,
}
impl ConfigurationEdit {
    pub(super) fn guard(&self) -> fc_storage::business::HttpsConfigurationGuard {
        let lease = self.lease.clone();
        Arc::new(move || {
            lease.active.load(Ordering::Acquire)
                && lease.inner.configuration_edit.load(Ordering::Acquire)
                && lease
                    .inner
                    .state
                    .try_lock()
                    .is_ok_and(|state| !state.enabled)
        })
    }
}
impl Drop for ConfigurationEdit {
    fn drop(&mut self) {
        self.lease.active.store(false, Ordering::Release);
    }
}
#[derive(Clone)]
pub struct WebService {
    inner: Arc<Inner>,
    execution: Option<TransactionExecutionFence>,
    local_control: bool,
}
impl WebService {
    /// Single nonblocking authority read for the existing network loop; no SQL,
    /// credentials, session lease, waiting or account details enter discovery.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn lan_discovery_payload(&self, address: &str) -> WebResult<Vec<u8>> {
        let room = self.current_classroom(address)?;
        fc_protocol::web::responses::lan_discovery(
            address,
            &room.school_name,
            room.class_name.as_deref(),
        )
        .map_err(|_| WebServiceError::Unavailable)
    }
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn current_classroom(
        &self,
        address: &str,
    ) -> WebResult<fc_protocol::web::responses::ClassroomEntry> {
        let snapshot = self
            .inner
            .authority
            .snapshot()
            .map_err(|_| WebServiceError::Unavailable)?;
        let health = self.inner.control.health_gate().status();
        if health.health != Health::Healthy || health.revision != snapshot.revision {
            return Err(WebServiceError::Unavailable);
        }
        let installation = snapshot.data.installation.as_ref();
        let class_name = installation
            .and_then(|i| i.current_class)
            .and_then(|id| {
                snapshot
                    .data
                    .classes
                    .iter()
                    .find(|c| c.id == id && c.enabled)
            })
            .map(|c| c.name.as_str());
        Ok(fc_protocol::web::responses::ClassroomEntry {
            address: address.to_owned(),
            school_name: installation
                .map_or("未来教室", |i| i.school_name.as_str())
                .to_owned(),
            class_name: class_name.map(str::to_owned),
            is_current: true,
        })
    }
    pub fn for_lan(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            execution: self.execution.clone(),
            local_control: false,
        }
    }
    pub fn for_local_control(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            execution: self.execution.clone(),
            local_control: true,
        }
    }
    pub fn set_local_control_ready(&self, ready: bool) {
        self.inner
            .local_control_ready
            .store(ready, Ordering::Release);
    }
    /// Non-blocking native-effect check. No Backend lock, database or password
    /// work; an old queued Web administrator action cannot survive revocation.
    pub fn web_session_current(&self, lease: SessionLease) -> bool {
        if lease.origin() != TrustedOrigin::Web || !self.runtime_execution_current() {
            return false;
        }
        let Ok(snapshot) = self.inner.authority.snapshot() else {
            return false;
        };
        if self.current(&snapshot).is_err() {
            return false;
        }
        let Ok(ledger) = self.inner.ledger.try_lock() else {
            return false;
        };
        let now = self.inner.clock.now();
        let Ok(actor) = ledger.sessions.actor(
            &snapshot.data,
            lease,
            now,
            self.inner.monotonic.monotonic_millis(),
            SessionPurpose::Manage,
        ) else {
            return false;
        };
        snapshot.data.authorize_management(&actor, now).is_ok() && self.current(&snapshot).is_ok()
    }
    /// Native local-runtime callback only, after its exact configure_lan call
    /// succeeded. LAN admission changes never revoke local page credentials.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_lan_ready(&self, ready: bool) -> WebResult<()> {
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        if ready && !self.inner.local_control_ready.load(Ordering::Acquire) {
            return Err(WebServiceError::Disabled);
        }
        state.enabled = ready;
        if !ready {
            state.clear_pairing();
            state.devices.clear();
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn has_execution_fence(&self) -> bool {
        self.execution.is_some()
    }
    /// Request-local only: no request deadline is installed in the global
    /// pairing service, and nested scopes can never relax an outer fence.
    pub(crate) fn with_execution_fence(&self, fence: TransactionExecutionFence) -> Self {
        let execution: TransactionExecutionFence = match &self.execution {
            Some(previous) => {
                let previous = previous.clone();
                Arc::new(move || previous() && fence())
            }
            None => fence,
        };
        Self {
            inner: self.inner.clone(),
            execution: Some(execution),
            local_control: self.local_control,
        }
    }
    fn execution_checkpoint(&self) -> WebResult<()> {
        if self.execution.as_ref().is_some_and(|fence| {
            !std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fence())).unwrap_or(false)
        }) {
            Err(WebServiceError::Unavailable)
        } else {
            Ok(())
        }
    }
    /// Session lease numbers are local to one backend, never installation IDs.
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub(super) fn new(
        ledger: Arc<Mutex<Ledger>>,
        control: SessionControl,
        authority: fc_runtime::authority::AuthorityReader<IdentityState>,
        clock: Arc<dyn Clock + Send + Sync>,
        monotonic: Arc<dyn MonotonicClock + Send + Sync>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                configuration_edit: AtomicBool::new(false),
                runtime_claim: AtomicU64::new(0),
                runtime_ready: AtomicBool::new(false),
                runtime_stopping: AtomicBool::new(false),
                runtime_epoch: AtomicU64::new(0),
                runtime_native_generation: AtomicU64::new(0),
                local_control_ready: AtomicBool::new(false),
                ledger,
                control,
                authority,
                clock,
                monotonic,
            }),
            execution: None,
            local_control: false,
        }
    }
    fn snapshot(&self) -> WebResult<Arc<AuthoritySnapshot<IdentityState>>> {
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            self.execution_checkpoint()?;
            if self.inner.control.0.closed.load(Ordering::Acquire)
                || self.inner.control.is_recovering()
            {
                return Err(WebServiceError::Disabled);
            }
            match self.inner.authority.snapshot() {
                Ok(snapshot) => {
                    let status = self.inner.control.health_gate().status();
                    if status.health == Health::Healthy
                        && status.revision == snapshot.revision
                        && status.auth_epoch == snapshot.auth_epoch
                    {
                        return Ok(snapshot);
                    }
                    if !matches!(status.health, Health::Healthy | Health::AuthorityUpdating) {
                        return Err(WebServiceError::Disabled);
                    }
                }
                Err(GateError::Updating) => {}
                Err(_) => return Err(WebServiceError::Disabled),
            }
            if Instant::now() >= deadline {
                return Err(WebServiceError::Busy);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn current(&self, snapshot: &AuthoritySnapshot<IdentityState>) -> WebResult<()> {
        self.execution_checkpoint()?;
        let status = self.inner.control.health_gate().status();
        if self.inner.control.0.closed.load(Ordering::Acquire) || self.inner.control.is_recovering()
        {
            return Err(WebServiceError::Disabled);
        }
        if status.health == Health::Healthy
            && status.revision == snapshot.revision
            && status.auth_epoch == snapshot.auth_epoch
        {
            Ok(())
        } else {
            Err(WebServiceError::Busy)
        }
    }
    fn admin(
        &self,
        ledger: &mut Ledger,
        state: &IdentityState,
        lease: SessionLease,
    ) -> WebResult<u64> {
        self.administrator(ledger, state, lease, true)
    }
    fn administrator(
        &self,
        ledger: &mut Ledger,
        state: &IdentityState,
        lease: SessionLease,
        local_only: bool,
    ) -> WebResult<u64> {
        let generation = self.inner.control.generation();
        self.inner
            .control
            .check(lease, generation)
            .map_err(|_| WebServiceError::Denied)?;
        let now = self.inner.clock.now();
        ledger.synchronize(
            &self.inner.control,
            state,
            now,
            self.inner.monotonic.monotonic_millis(),
        );
        let actor = ledger
            .sessions
            .actor(
                state,
                lease,
                now,
                self.inner.monotonic.monotonic_millis(),
                SessionPurpose::Manage,
            )
            .map_err(|_| WebServiceError::Denied)?;
        let authority = state
            .authority(actor.principal_id)
            .map_err(|_| WebServiceError::Denied)?;
        (if local_only {
            authority.authorize_global_local(&actor, now)
        } else {
            authority.authorize_global(&actor, now)
        })
        .map_err(|_| WebServiceError::Denied)?;
        self.inner
            .control
            .check(lease, generation)
            .map_err(|_| WebServiceError::Denied)?;
        Ok(generation)
    }
    fn admin_current(
        &self,
        snapshot: &AuthoritySnapshot<IdentityState>,
        ledger: &mut Ledger,
        lease: SessionLease,
        generation: u64,
    ) -> WebResult<()> {
        if self.admin(ledger, &snapshot.data, lease)? != generation {
            return Err(WebServiceError::Denied);
        }
        self.current(snapshot)?;
        self.inner
            .control
            .check(lease, generation)
            .map_err(|_| WebServiceError::Denied)
    }
    fn sweep(
        &self,
        state: &mut State,
        ledger: &mut Ledger,
        identity: &IdentityState,
        tick: u64,
    ) -> WebResult<()> {
        if !self.local_control && !self.runtime_execution_current() {
            state.enabled = false;
            state.clear_pairing();
            state.devices.clear();
            state.clear_pages();
            ledger.sessions.revoke_web();
        }
        if let Err(error) = state.tick(tick) {
            ledger.sessions.revoke_web();
            return Err(error);
        }
        let now = self.inner.clock.now();
        ledger.synchronize(&self.inner.control, identity, now, tick);
        ledger.sessions.prune(identity, now, tick);
        state.devices.retain(|d| {
            ledger
                .sessions
                .actor(identity, d.lease, now, tick, SessionPurpose::Manage)
                .is_ok()
        });
        state
            .requests
            .retain(|r| Self::target(identity, r.target).is_ok());
        if state.window.as_ref().is_some_and(|w| {
            self.inner.control.generation() != w.local_generation
                || self.admin(ledger, identity, w.approver).is_err()
        }) {
            state.clear_pairing();
        }
        Ok(())
    }
    fn target(identity: &IdentityState, id: PrincipalId) -> WebResult<Target> {
        let account = identity.account(id).map_err(|_| WebServiceError::Denied)?;
        if !account.principal.enabled
            || account.must_change_password
            || Some(account.principal.school_id)
                != identity.installation.as_ref().map(|i| i.school_id)
        {
            return Err(WebServiceError::Denied);
        }
        Ok(Target {
            account: account.clone(),
            authority: identity
                .authority(id)
                .map_err(|_| WebServiceError::Denied)?,
            current_class: identity.installation.as_ref().and_then(|i| i.current_class),
        })
    }
    #[cfg(test)]
    fn configuration_in_progress(&self) -> bool {
        self.inner.configuration_edit.load(Ordering::Acquire)
    }
    /// Only trusted local settings composition can claim this slot. The
    /// disabled check and Enable exclusion serialize under the same state lock.
    pub(super) fn configuration_edit(&self, admin: SessionLease) -> WebResult<ConfigurationEdit> {
        let snapshot = self.snapshot()?;
        let state = self
            .inner
            .state
            .try_lock()
            .map_err(|_| WebServiceError::Busy)?;
        let mut ledger = self
            .inner
            .ledger
            .try_lock()
            .map_err(|_| WebServiceError::Busy)?;
        let generation = self.administrator(&mut ledger, &snapshot.data, admin, false)?;
        self.current(&snapshot)?;
        if self.administrator(&mut ledger, &snapshot.data, admin, false)? != generation {
            return Err(WebServiceError::Denied);
        }
        if state.enabled || self.inner.runtime_claim.load(Ordering::Acquire) != 0 {
            return Err(WebServiceError::Busy);
        }
        self.inner
            .configuration_edit
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| WebServiceError::Busy)?;
        Ok(ConfigurationEdit {
            lease: Arc::new(ConfigurationLease {
                inner: self.inner.clone(),
                active: AtomicBool::new(true),
            }),
        })
    }
    /// Logical Web admission only. HTTP/TLS deployment separately owns actual
    /// listening; this service never creates a URL reservation or opens a port.
    pub fn set_enabled(&self, admin: SessionLease, enabled: bool) -> WebResult<()> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        self.sweep(
            &mut state,
            &mut ledger,
            &snapshot.data,
            self.inner.monotonic.monotonic_millis(),
        )?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        if enabled
            && (self.inner.configuration_edit.load(Ordering::Acquire)
                || (self.inner.runtime_claim.load(Ordering::Acquire) != 0
                    && (!self.inner.runtime_ready.load(Ordering::Acquire)
                        || !self.runtime_execution_current())))
        {
            return Err(WebServiceError::Busy);
        }
        if enabled && self.inner.runtime_claim.load(Ordering::Acquire) == 0 {
            // Existing explicit finite diagnostic composition. Normal product
            // composition exclusively uses the physical runtime reservation.
            self.inner.runtime_stopping.store(false, Ordering::Release);
            self.inner.runtime_epoch.fetch_or(1, Ordering::AcqRel);
        }
        if !enabled {
            self.negative_runtime_stop();
        }
        state.enabled = enabled;
        if !enabled {
            state.clear_pairing();
            state.devices.clear();
            state.clear_pages();
            ledger.sessions.revoke_web();
        }
        Ok(())
    }
    pub(super) fn close(&self) {
        if let Ok(mut state) = self.inner.state.lock() {
            state.enabled = false;
            state.clear_pairing();
            state.devices.clear();
            state.clear_pages();
            if let Ok(mut ledger) = self.inner.ledger.lock() {
                ledger.sessions.revoke_web();
            }
        } else {
            self.inner.control.fault();
        }
    }
    pub fn begin_pairing(&self, admin: SessionLease) -> WebResult<PairingWindow> {
        self.begin_pairing_inner(admin, None)
    }
    pub fn begin_pairing_for_runtime(
        &self,
        admin: SessionLease,
        generation: u64,
    ) -> WebResult<PairingWindow> {
        self.begin_pairing_inner(admin, Some(generation))
    }
    fn begin_pairing_inner(
        &self,
        admin: SessionLease,
        expected_generation: Option<u64>,
    ) -> WebResult<PairingWindow> {
        let code =
            PairingCode::generate(&mut PlatformRandom).map_err(|_| WebServiceError::Unavailable)?;
        let shown = PairingCode::parse(code.expose_text().as_str().to_owned())
            .map_err(|_| WebServiceError::Unavailable)?;
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let tick = self.inner.monotonic.monotonic_millis();
        let deadline = tick
            .checked_add(PAIR_WINDOW_MILLIS)
            .ok_or(WebServiceError::Overflow)?;
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        let local_generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        if !state.enabled {
            return Err(WebServiceError::Disabled);
        }
        self.admin_current(&snapshot, &mut ledger, admin, local_generation)?;
        if expected_generation.is_some_and(|expected| self.runtime_generation() != Some(expected)) {
            return Err(WebServiceError::Disabled);
        }
        state.clear_pairing();
        let id = state.next()?;
        state.window = Some(Window {
            id,
            approver: admin,
            local_generation,
            deadline,
            code: Some(code),
        });
        Ok(PairingWindow {
            id,
            code: shown,
            expires_in_millis: PAIR_WINDOW_MILLIS,
        })
    }
    pub fn close_pairing(&self, admin: SessionLease) -> WebResult<()> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        state.clear_pairing();
        Ok(())
    }
    pub fn request_pairing(
        &self,
        code: PairingCode,
        login: &str,
        device_name: &str,
    ) -> WebResult<PairingReceipt> {
        normalized_name(login, 64).map_err(|_| WebServiceError::Invalid)?;
        if device_name.is_empty()
            || device_name.len() > 256
            || device_name.chars().count() > 64
            || device_name.chars().any(char::is_control)
            || device_name.trim().is_empty()
        {
            return Err(WebServiceError::Invalid);
        }
        let secret =
            WebSecret::generate(&mut PlatformRandom).map_err(|_| WebServiceError::Unavailable)?;
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let tick = self.inner.monotonic.monotonic_millis();
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        if !state.enabled {
            return Err(WebServiceError::Disabled);
        }
        self.execution_checkpoint()?;
        if tick.saturating_sub(state.attempt_start) >= PAIR_WINDOW_MILLIS {
            state.attempt_start = tick;
            state.attempts = 0;
        }
        if state.attempts >= PAIR_ATTEMPTS {
            state.clear_pairing();
            return Err(WebServiceError::RateLimited);
        }
        state.attempts += 1;
        let window = state.window.as_mut().ok_or(WebServiceError::Denied)?;
        if !window
            .code
            .as_ref()
            .is_some_and(|expected| expected.matches(&code))
        {
            return Err(WebServiceError::Denied);
        }
        // Consume even when a supplied account is unavailable: the code cannot
        // be reused as an account-enumeration oracle or to create many requests.
        window.code = None;
        let (window_id, approver, generation, window_deadline) = (
            window.id,
            window.approver,
            window.local_generation,
            window.deadline,
        );
        let account = snapshot
            .data
            .account_by_login(login)
            .map_err(|_| WebServiceError::Denied)?;
        Self::target(&snapshot.data, account.principal.id)?;
        if state.requests.len() >= MAX_PAIR_REQUESTS {
            return Err(WebServiceError::Capacity);
        }
        self.admin_current(&snapshot, &mut ledger, approver, generation)?;
        if self.inner.monotonic.monotonic_millis() >= window_deadline {
            return Err(WebServiceError::Denied);
        }
        self.execution_checkpoint()?;
        let id = state.next()?;
        state.requests.push(Request {
            id,
            window: window_id,
            target: account.principal.id,
            device_name: device_name.into(),
            verifier: secret.verifier(),
            next_poll: tick,
            approved: None,
        });
        Ok(PairingReceipt {
            request_id: id,
            poll_secret: secret,
        })
    }
    pub fn pending(&self, admin: SessionLease) -> WebResult<Vec<PairingReview>> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        self.sweep(
            &mut state,
            &mut ledger,
            &snapshot.data,
            self.inner.monotonic.monotonic_millis(),
        )?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        state
            .requests
            .iter()
            .map(|r| {
                let target = Self::target(&snapshot.data, r.target)?;
                Ok(PairingReview {
                    request_id: r.id,
                    identity_revision: snapshot.data.revision,
                    principal_id: r.target,
                    login_name: target.account.login_name,
                    display_name: target.account.display_name,
                    device_name: r.device_name.clone(),
                    role: target.account.principal.role,
                    assignments: target.authority.assignments,
                    current_class: target.current_class,
                    approved: r.approved.is_some(),
                })
            })
            .collect()
    }
    /// Reads one authority revision and one state/ledger critical section.
    /// This neither reveals credentials nor renews any local or Web lease.
    pub fn management_snapshot(&self, admin: SessionLease) -> WebResult<ManagementSnapshot> {
        // Authority publication may wait briefly; keep that wait outside both
        // business locks and reject a superseded snapshot after acquiring them.
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let tick = self.inner.monotonic.monotonic_millis();
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        let view = if state.enabled {
            let pending = state
                .requests
                .iter()
                .map(|r| {
                    let target = Self::target(&snapshot.data, r.target)?;
                    Ok(PairingReview {
                        request_id: r.id,
                        identity_revision: snapshot.data.revision,
                        principal_id: r.target,
                        login_name: target.account.login_name,
                        display_name: target.account.display_name,
                        device_name: r.device_name.clone(),
                        role: target.account.principal.role,
                        assignments: target.authority.assignments,
                        current_class: target.current_class,
                        approved: r.approved.is_some(),
                    })
                })
                .collect::<WebResult<Vec<_>>>()?;
            ManagementSnapshot {
                enabled: true,
                window: state.window.as_ref().map(|w| WindowStatus {
                    id: w.id,
                    remaining_millis: w.deadline.saturating_sub(tick),
                    code_available: w.code.is_some(),
                }),
                pending,
                devices: state
                    .devices
                    .iter()
                    .map(|d| WebDevice {
                        device_id: d.lease.id(),
                        principal_id: d.lease.principal_id(),
                        device_name: d.name.clone(),
                    })
                    .collect(),
            }
        } else {
            ManagementSnapshot {
                enabled: false,
                window: None,
                pending: Vec::new(),
                devices: Vec::new(),
            }
        };
        // Building a view grants no permission: the original exact local lease,
        // generation and authority snapshot must still pass at publication.
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        Ok(view)
    }
    pub fn approve(
        &self,
        admin: SessionLease,
        id: u64,
        expected_identity_revision: Revision,
    ) -> WebResult<()> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        self.sweep(
            &mut state,
            &mut ledger,
            &snapshot.data,
            self.inner.monotonic.monotonic_millis(),
        )?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        if snapshot.data.revision != expected_identity_revision {
            return Err(WebServiceError::Busy);
        }
        let r = state
            .requests
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or(WebServiceError::Denied)?;
        let approved = Self::target(&snapshot.data, r.target)?;
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        r.approved = Some(approved);
        Ok(())
    }
    pub fn reject(&self, admin: SessionLease, id: u64) -> WebResult<()> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        state.requests.retain(|r| r.id != id);
        Ok(())
    }
    pub fn poll(&self, id: u64, proof: &WebSecret) -> WebResult<PairingPoll> {
        // Generate outside either lock. Even a broken CSPRNG cannot make the
        // browser CSRF secret equal to its HttpOnly bearer cookie.
        let cookie =
            WebSecret::generate(&mut PlatformRandom).map_err(|_| WebServiceError::Unavailable)?;
        let csrf =
            WebSecret::generate(&mut PlatformRandom).map_err(|_| WebServiceError::Unavailable)?;
        if cookie.verifier().verify(&csrf) {
            return Err(WebServiceError::Unavailable);
        }
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let tick = self.inner.monotonic.monotonic_millis();
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        if !state.enabled {
            return Err(WebServiceError::Disabled);
        }
        let window = state.window.as_ref().ok_or(WebServiceError::Denied)?;
        let (window_id, approver, generation, deadline) = (
            window.id,
            window.approver,
            window.local_generation,
            window.deadline,
        );
        let index = state
            .requests
            .iter()
            .position(|r| r.id == id && r.window == window_id && r.verifier.verify(proof))
            .ok_or(WebServiceError::Denied)?;
        let request = &mut state.requests[index];
        if tick < request.next_poll {
            return Err(WebServiceError::RateLimited);
        }
        self.execution_checkpoint()?;
        request.next_poll = tick.checked_add(500).ok_or(WebServiceError::Overflow)?;
        let Some(approved) = &request.approved else {
            return Ok(PairingPoll::Pending);
        };
        if *approved != Self::target(&snapshot.data, request.target)? {
            return Err(WebServiceError::Denied);
        }
        if state.devices.len() >= MAX_WEB_DEVICES {
            return Err(WebServiceError::Capacity);
        }
        if state.devices.iter().any(|d| d.cookie.verify(&cookie)) {
            return Err(WebServiceError::Unavailable);
        }
        let request = &state.requests[index];
        // sweep's administrator check can absorb later local input. Validate
        // and prune at a fresh instant, never at the earlier polling timestamp.
        let now = self.inner.clock.now();
        let issue_tick = self.inner.monotonic.monotonic_millis();
        let lease = ledger
            .sessions
            .issue_approved_web(
                &snapshot.data,
                approver,
                request.target,
                now,
                issue_tick,
                WEB_SESSION_MILLIS,
                next_day(now).map_err(|_| WebServiceError::Unavailable)?,
            )
            .map_err(|_| WebServiceError::Denied)?;
        if let Err(error) = self.admin_current(&snapshot, &mut ledger, approver, generation) {
            ledger.sessions.revoke_exact(lease);
            return Err(error);
        }
        if self.inner.monotonic.monotonic_millis() >= deadline {
            ledger.sessions.revoke_exact(lease);
            return Err(WebServiceError::Denied);
        }
        if let Err(error) = self.execution_checkpoint() {
            ledger.sessions.revoke_exact(lease);
            return Err(error);
        }
        let request = state.requests.remove(index);
        let device = WebDevice {
            device_id: lease.id(),
            principal_id: lease.principal_id(),
            device_name: request.device_name.clone(),
        };
        let csrf_text = csrf.expose_hex();
        state.devices.push(Device {
            cookie: cookie.verifier(),
            csrf,
            lease,
            name: request.device_name,
        });
        Ok(PairingPoll::Granted(IssuedWebSession {
            cookie,
            csrf: csrf_text,
            device,
        }))
    }
    /// File-worker checkpoint using the latest published identity and exact
    /// original device lease. No Backend mutex, SQL or activity renewal.
    pub fn check_material_lease(
        &self,
        lease: SessionLease,
        scope: MaterialScope,
        classes: &[ClassId],
    ) -> WebResult<()> {
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            match self.check_material_lease_once(lease, scope, classes) {
                Err(WebServiceError::Busy) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1))
                }
                result => return result,
            }
        }
    }
    fn check_material_lease_once(
        &self,
        lease: SessionLease,
        scope: MaterialScope,
        classes: &[ClassId],
    ) -> WebResult<()> {
        if lease.origin() != TrustedOrigin::Web {
            return Err(WebServiceError::Denied);
        }
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let tick = self.inner.monotonic.monotonic_millis();
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        if (!state.enabled && !self.local_control)
            || !(state.devices.iter().any(|d| d.lease == lease)
                || state.pages.iter().any(|p| p.lease == lease))
        {
            return Err(WebServiceError::Denied);
        }
        let actor = ledger
            .sessions
            .actor(
                &snapshot.data,
                lease,
                self.inner.clock.now(),
                tick,
                SessionPurpose::Manage,
            )
            .map_err(|_| WebServiceError::Denied)?;
        // Authority publication already validated this immutable identity.
        // Repeating full IdentityState::validate for each 32KiB hash block is
        // quadratic in a school's roster; check the same authorization rules
        // against its current trusted fields without revalidating the catalog.
        let identity = &snapshot.data;
        let authority = identity
            .authority(actor.principal_id)
            .map_err(|_| WebServiceError::Denied)?;
        authority
            .validate_actor(&actor, self.inner.clock.now())
            .map_err(|_| WebServiceError::Denied)?;
        let account = identity
            .account(actor.principal_id)
            .map_err(|_| WebServiceError::Denied)?;
        if account.must_change_password
            || identity.account(scope.teacher_id).is_err()
            || !identity.subjects.iter().any(|s| s.id == scope.subject_id)
        {
            return Err(WebServiceError::Denied);
        }
        match account.principal.role {
            Role::GlobalAdmin => {}
            Role::User => return Err(WebServiceError::Denied),
            Role::TeacherAdmin => {
                if actor.principal_id != scope.teacher_id
                    || !identity.assignments.iter().any(|a| {
                        a.teacher_id == scope.teacher_id
                            && a.subject_id == scope.subject_id
                            && identity.is_teacher(scope.teacher_id, a.class_id, scope.subject_id)
                    })
                {
                    return Err(WebServiceError::Denied);
                }
            }
        }
        if classes.len() > MAX_CLASSES
            || classes.iter().enumerate().any(|(i, c)| {
                classes[..i].contains(c)
                    || !snapshot
                        .data
                        .is_teacher(scope.teacher_id, *c, scope.subject_id)
            })
        {
            return Err(WebServiceError::Denied);
        }
        self.current(&snapshot)
    }

    /// Worker-minted authorization for each actual transport send. The returned
    /// check never takes a waiting lock, reads SQL, refreshes activity or adopts
    /// a newer authority publication. A local lock does not revoke a Web lease.
    #[cfg(any(windows, test))]
    pub(crate) fn material_send_fence(
        &self,
        lease: SessionLease,
        scope: MaterialScope,
        classes: &[ClassId],
        lifetime: TransactionExecutionFence,
    ) -> WebResult<(Revision, TransactionExecutionFence)> {
        self.execution_checkpoint()?;
        // Capture BEFORE any revision check, including the potentially waiting
        // worker authorization. A publication/rollback cannot revive this token.
        let cancelled = self.inner.control.health_gate().cancellation();
        self.check_material_lease(lease, scope, classes)?;
        let snapshot = self.snapshot()?;
        if cancelled.is_cancelled() {
            return Err(WebServiceError::Denied);
        }
        let revision = snapshot.revision;
        let inner = self.inner.clone();
        let runtime_epoch = inner.runtime_epoch.load(Ordering::Acquire);
        let local_control = self.local_control;
        let last_tick = AtomicU64::new(inner.monotonic.monotonic_millis());
        let invalid = AtomicBool::new(false);
        let fence: TransactionExecutionFence = Arc::new(move || {
            let check = || {
                if (if local_control {
                    !inner.local_control_ready.load(Ordering::Acquire)
                } else {
                    runtime_epoch & 1 == 0
                        || inner.runtime_epoch.load(Ordering::Acquire) != runtime_epoch
                }) || invalid.load(Ordering::Acquire)
                    || cancelled.is_cancelled()
                    || inner.control.0.closed.load(Ordering::Acquire)
                    || inner.control.is_recovering()
                    || !lifetime()
                {
                    return false;
                }
                let Ok(state) = inner.state.try_lock() else {
                    return false;
                };
                let Ok(ledger) = inner.ledger.try_lock() else {
                    return false;
                };
                let tick = inner.monotonic.monotonic_millis();
                let previous = last_tick.fetch_max(tick, Ordering::AcqRel);
                if tick < previous || state.last_tick.is_some_and(|last| tick < last) {
                    invalid.store(true, Ordering::Release);
                    return false;
                }
                if (!state.enabled && !local_control)
                    || !(state.devices.iter().any(|d| d.lease == lease)
                        || state.pages.iter().any(|p| p.lease == lease))
                {
                    return false;
                }
                // The immutable snapshot's scope was authorized on the worker;
                // only this exact still-live session/device can use it. actor()
                // checks the original absolute/wall times without renewing them.
                if ledger
                    .sessions
                    .actor(
                        &snapshot.data,
                        lease,
                        inner.clock.now(),
                        tick,
                        SessionPurpose::Manage,
                    )
                    .is_err()
                {
                    return false;
                }
                inner.runtime_epoch.load(Ordering::Acquire) == runtime_epoch
                    && !cancelled.is_cancelled()
                    && !inner.control.0.closed.load(Ordering::Acquire)
                    && !inner.control.is_recovering()
                    && lifetime()
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).unwrap_or(false)
        });
        if !fence() {
            return Err(WebServiceError::Denied);
        }
        Ok((revision, fence))
    }

    fn issue_page(&self, account: &UserAccount) -> WebResult<PageToken> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let tick = self.inner.monotonic.monotonic_millis();
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        if !state.enabled && !self.local_control {
            return Err(WebServiceError::Disabled);
        }
        let current = snapshot
            .data
            .account(account.principal.id)
            .map_err(|_| WebServiceError::Denied)?;
        if current != account || !account.principal.enabled {
            return Err(WebServiceError::Denied);
        }
        if state.page_key.is_none() {
            state.page_key = Some(
                PageKey::generate(&mut PlatformRandom).map_err(|_| WebServiceError::Unavailable)?,
            );
        }
        state
            .page_key
            .as_ref()
            .ok_or(WebServiceError::Unavailable)?
            .issue(
                account.principal.id.get(),
                account.principal.auth_epoch.get(),
                &mut PlatformRandom,
            )
            .map_err(|_| WebServiceError::Unavailable)
    }

    /// Signed page credentials outlive the bounded access-lease cache. Eviction
    /// never requires a still-open page to re-enter its password.
    pub fn authenticate_page(&self, proof: &PageToken) -> WebResult<AuthenticatedWeb> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let now = self.inner.clock.now();
        let tick = self.inner.monotonic.monotonic_millis();
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        if !state.enabled && !self.local_control {
            return Err(WebServiceError::Disabled);
        }
        let key = state.page_key.as_ref().ok_or(WebServiceError::Denied)?;
        let (id, epoch) = key.verify(proof).map_err(|_| WebServiceError::Denied)?;
        let id = PrincipalId::new(id).map_err(|_| WebServiceError::Denied)?;
        let account = snapshot
            .data
            .account(id)
            .map_err(|_| WebServiceError::Denied)?;
        let verifier = proof.verifier();
        if !account.principal.enabled
            || account.principal.auth_epoch.get() != epoch
            || Some(account.principal.school_id)
                != snapshot.data.installation.as_ref().map(|i| i.school_id)
            || state.revoked_pages.iter().any(|page| {
                page.principal == id
                    && page.epoch == account.principal.auth_epoch
                    && verifier.matches(&page.verifier)
            })
        {
            return Err(WebServiceError::Denied);
        }
        let csrf = key
            .csrf(proof)
            .map_err(|_| WebServiceError::Denied)?
            .expose_hex();
        let purpose = if account.must_change_password {
            SessionPurpose::ChangeInitialPassword
        } else {
            SessionPurpose::Manage
        };
        let lease = if let Some(page) = state
            .pages
            .iter_mut()
            .find(|page| verifier.matches(&page.verifier))
        {
            page.last_used = tick;
            if ledger
                .sessions
                .actor(&snapshot.data, page.lease, now, tick, purpose)
                .is_err()
            {
                page.lease = ledger
                    .sessions
                    .issue_verified_web_page(
                        account,
                        tick,
                        WEB_SESSION_MILLIS,
                        next_day(now).map_err(|_| WebServiceError::Unavailable)?,
                    )
                    .map_err(|_| WebServiceError::Capacity)?;
            }
            page.lease
        } else {
            if state.pages.len() >= MAX_WEB_DEVICES {
                let index = state
                    .pages
                    .iter()
                    .enumerate()
                    .filter(|(_, page)| tick.saturating_sub(page.last_used) >= 30_000)
                    .min_by_key(|(_, p)| p.last_used)
                    .map(|(i, _)| i)
                    .ok_or(WebServiceError::Capacity)?;
                let old = state.pages.remove(index);
                ledger.sessions.revoke_exact(old.lease);
            }
            let lease = ledger
                .sessions
                .issue_verified_web_page(
                    account,
                    tick,
                    WEB_SESSION_MILLIS,
                    next_day(now).map_err(|_| WebServiceError::Unavailable)?,
                )
                .map_err(|_| WebServiceError::Capacity)?;
            state.pages.push(PageSession {
                verifier,
                lease,
                last_used: tick,
            });
            lease
        };
        let authority = snapshot
            .data
            .authority(id)
            .map_err(|_| WebServiceError::Denied)?;
        self.current(&snapshot)?;
        Ok(AuthenticatedWeb {
            lease,
            csrf,
            account: account.clone(),
            assignments: authority.assignments,
            current_class: snapshot
                .data
                .installation
                .as_ref()
                .and_then(|i| i.current_class),
        })
    }

    /// Revoke the authenticated browser grant, including attempts to resume it
    /// after its access lease expires. Other grants and the account epoch stay live.
    pub(crate) fn logout_session(&self, lease: SessionLease) -> WebResult<()> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let tick = self.inner.monotonic.monotonic_millis();
        self.current(&snapshot)?;
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        let (principal, epoch) = {
            let actor = ledger
                .sessions
                .actor(
                    &snapshot.data,
                    lease,
                    self.inner.clock.now(),
                    tick,
                    SessionPurpose::ChangeInitialPassword,
                )
                .map_err(|_| WebServiceError::Denied)?;
            (actor.principal_id, actor.auth_epoch)
        };
        self.current(&snapshot)?;
        if let Some(index) = state.pages.iter().position(|page| page.lease == lease) {
            state.revoked_pages.retain(|page| {
                snapshot.data.account(page.principal).is_ok_and(|account| {
                    account.principal.enabled && account.principal.auth_epoch == page.epoch
                })
            });
            // A signed proof has no idle expiry. Never evict a current
            // revocation or silently rotate the grants of other users.
            if state.revoked_pages.len() >= MAX_REVOKED_PAGES {
                return Err(WebServiceError::Capacity);
            }
            let page = state.pages.swap_remove(index);
            state.revoked_pages.push(RevokedPage {
                verifier: page.verifier,
                principal,
                epoch,
            });
        } else if let Some(index) = state
            .devices
            .iter()
            .position(|device| device.lease == lease)
        {
            state.devices.swap_remove(index);
        } else {
            return Err(WebServiceError::Denied);
        }
        ledger.sessions.revoke_exact(lease);
        Ok(())
    }

    pub fn authenticate(&self, cookie: &WebSecret) -> WebResult<AuthenticatedWeb> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let tick = self.inner.monotonic.monotonic_millis();
        self.sweep(&mut state, &mut ledger, &snapshot.data, tick)?;
        if !state.enabled {
            return Err(WebServiceError::Disabled);
        }
        let device = state
            .devices
            .iter()
            .find(|d| d.cookie.verify(cookie))
            .ok_or(WebServiceError::Denied)?;
        ledger
            .sessions
            .actor(
                &snapshot.data,
                device.lease,
                self.inner.clock.now(),
                tick,
                SessionPurpose::Manage,
            )
            .map_err(|_| WebServiceError::Denied)?;
        let target = Self::target(&snapshot.data, device.lease.principal_id())?;
        self.current(&snapshot)?;
        Ok(AuthenticatedWeb {
            lease: device.lease,
            csrf: device.csrf.expose_hex(),
            account: target.account,
            assignments: target.authority.assignments,
            current_class: target.current_class,
        })
    }
    pub fn devices(&self, admin: SessionLease) -> WebResult<Vec<WebDevice>> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        self.sweep(
            &mut state,
            &mut ledger,
            &snapshot.data,
            self.inner.monotonic.monotonic_millis(),
        )?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        Ok(state
            .devices
            .iter()
            .map(|d| WebDevice {
                device_id: d.lease.id(),
                principal_id: d.lease.principal_id(),
                device_name: d.name.clone(),
            })
            .collect())
    }
    pub fn revoke_device(&self, admin: SessionLease, device_id: u64) -> WebResult<()> {
        let snapshot = self.snapshot()?;
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        let mut ledger = self
            .inner
            .ledger
            .lock()
            .map_err(|_| WebServiceError::Unavailable)?;
        self.current(&snapshot)?;
        let generation = self.admin(&mut ledger, &snapshot.data, admin)?;
        self.admin_current(&snapshot, &mut ledger, admin, generation)?;
        if let Some(i) = state.devices.iter().position(|d| d.lease.id() == device_id) {
            let device = state.devices.remove(i);
            ledger.sessions.revoke_exact(device.lease);
        }
        Ok(())
    }
}
/// Accept bearer credentials only in this one host-only cookie, never in a
/// query, JSON actor, Authorization header, or a client-selected cookie name.
pub fn cookie_secret(header: &[u8]) -> WebResult<WebSecret> {
    if header.len() > 4096 || !header.iter().all(|b| *b >= 32 && *b < 127) {
        return Err(WebServiceError::Invalid);
    }
    let text = std::str::from_utf8(header).map_err(|_| WebServiceError::Invalid)?;
    let mut found = None;
    for (index, part) in text.split(';').enumerate() {
        if index >= 32 {
            return Err(WebServiceError::Invalid);
        }
        let (name, value) = part
            .trim()
            .split_once('=')
            .ok_or(WebServiceError::Invalid)?;
        if name == COOKIE_NAME {
            if found.is_some() {
                return Err(WebServiceError::Invalid);
            }
            found =
                Some(WebSecret::parse_hex(value.to_owned()).map_err(|_| WebServiceError::Invalid)?);
        }
    }
    found.ok_or(WebServiceError::Denied)
}
pub fn session_cookie(secret: &WebSecret) -> SecretText {
    SecretText::new(format!(
        "{COOKIE_NAME}={}; Path=/; Secure; HttpOnly; SameSite=Strict",
        secret.expose_hex().as_str()
    ))
}
pub const CLEAR_SESSION_COOKIE: &str =
    "__Host-FutureClassroom=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0";

#[cfg(test)]
mod tests {
    include!("web/tests.rs");
    mod runtime_tests {
        use super::*;
        include!("web/runtime_tests.rs");
    }
    mod material_send_fence_tests {
        use super::*;
        include!("web/material_send_fence_tests.rs");
    }
}
