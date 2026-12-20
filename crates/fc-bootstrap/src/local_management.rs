//! Process-owned discovery for the verified loopback management listener.
//! No URL or path supplied by a browser can redirect the tray's browser action.
use std::sync::atomic::{AtomicU16, Ordering};

static PORT: AtomicU16 = AtomicU16::new(0);

pub fn url(settings: bool) -> Option<String> {
    let port = PORT.load(Ordering::Acquire);
    (port != 0).then(|| {
        format!(
            "https://127.0.0.1:{port}/fc/#{}",
            if settings {
                "/admin/display"
            } else {
                "/admin/status"
            }
        )
    })
}

pub fn quick_connect_url() -> Option<String> {
    let port = PORT.load(Ordering::Acquire);
    (port != 0).then(|| format!("https://127.0.0.1:{port}/fc/#/connect"))
}

pub fn about_url() -> Option<String> {
    let port = PORT.load(Ordering::Acquire);
    (port != 0).then(|| format!("https://127.0.0.1:{port}/fc/#/about"))
}

/// The network owner publishes after native TLS and application attachment,
/// and clears before stopping admission. This grants no user authorization.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn publish(port: u16) {
    PORT.store(port, Ordering::Release);
}

#[cfg(test)]
mod tests {
    #[test]
    fn route_is_always_a_loopback_https_origin() {
        super::publish(18443);
        assert_eq!(
            super::url(true).as_deref(),
            Some("https://127.0.0.1:18443/fc/#/admin/display")
        );
        assert_eq!(
            super::url(false).as_deref(),
            Some("https://127.0.0.1:18443/fc/#/admin/status")
        );
        assert_eq!(
            super::quick_connect_url().as_deref(),
            Some("https://127.0.0.1:18443/fc/#/connect")
        );
        assert_eq!(
            super::about_url().as_deref(),
            Some("https://127.0.0.1:18443/fc/#/about")
        );
        super::publish(0);
        assert!(super::about_url().is_none());
        assert!(super::url(true).is_none());
        assert!(super::quick_connect_url().is_none());
    }
}
