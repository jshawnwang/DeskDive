//! EWMH virtual-desktop (workspace) scoping: pin observe/act to one
//! desktop so the agent desk never sees or touches the user's workspace.
//! X11 capture only ever sees the visible desktop, so observe refuses
//! outside the pinned desktop instead of switching; act may switch to
//! the pinned desktop and returns afterwards (see driver hooks).

use super::*;

/// `_NET_WM_DESKTOP` value for windows present on every desktop.
pub(super) const STICKY: u32 = 0xFFFF_FFFF;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceStatus {
    /// `_NET_CURRENT_DESKTOP`, when the window manager publishes it.
    pub current: Option<u32>,
    /// `_NET_NUMBER_OF_DESKTOPS`, when published.
    pub count: Option<u32>,
    /// `_NET_DESKTOP_NAMES`, when published.
    pub names: Vec<String>,
    /// Configured pinned desktop (resolved index), when set.
    pub pinned: Option<u32>,
}

impl WorkspaceStatus {
    pub fn supported(&self) -> bool {
        self.current.is_some()
    }
    pub fn describe(&self) -> String {
        let name = |index: u32| {
            self.names
                .get(index as usize)
                .map(|name| format!(" ({name})"))
                .unwrap_or_default()
        };
        match (self.current, self.pinned) {
            (Some(current), Some(pinned)) => format!(
                "current desktop {current}{}, pinned desktop {pinned}{}, {} desktops",
                name(current),
                name(pinned),
                self.count.map_or_else(|| "?".into(), |c| c.to_string())
            ),
            (Some(current), None) => format!(
                "current desktop {current}{}, no pinned desktop configured",
                name(current)
            ),
            (None, Some(pinned)) => format!(
                "window manager does not publish _NET_CURRENT_DESKTOP; pinned desktop {pinned} cannot be enforced"
            ),
            (None, None) => "window manager does not publish _NET_CURRENT_DESKTOP".into(),
        }
    }
}

/// Parse a CARDINAL property reply value (little-endian u32s as x11rb
/// returns them in `value` for format 32).
pub(super) fn parse_cardinal(value: &[u8]) -> Option<u32> {
    let bytes: [u8; 4] = value.get(..4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Parse `_NET_DESKTOP_NAMES`: NUL-separated UTF-8 strings.
pub(super) fn parse_desktop_names(value: &[u8]) -> Vec<String> {
    value
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

/// Resolve the pinned desktop from config index and/or name.
pub(super) fn resolve_pinned(
    index: Option<u32>,
    name: Option<&str>,
    names: &[String],
) -> Result<Option<u32>, DesktopError> {
    let by_name = match name {
        Some(name) => Some(
            names
                .iter()
                .position(|candidate| candidate == name)
                .map(|position| position as u32)
                .ok_or_else(|| {
                    DesktopError::Unavailable(format!(
                        "pinned desktop name {name:?} not found in _NET_DESKTOP_NAMES {names:?}"
                    ))
                })?,
        ),
        None => None,
    };
    match (index, by_name) {
        (Some(index), Some(by_name)) if index != by_name => {
            Err(DesktopError::Unavailable(format!(
                "pinned_desktop index {index} and pinned_desktop_name resolve to different desktops ({by_name})"
            )))
        }
        (Some(index), _) => Ok(Some(index)),
        (None, by_name) => Ok(by_name),
    }
}

/// Is a window on `desktop` inside the pinned scope? Sticky windows
/// (all desktops) are in scope; unknown desktop is out of scope when
/// pinned (fail closed), in scope when unpinned.
pub(super) fn in_scope(pinned: Option<u32>, desktop: Option<u32>) -> bool {
    match pinned {
        None => true,
        Some(pinned) => desktop == Some(pinned) || desktop == Some(STICKY),
    }
}

pub(super) fn refuse_outside(pinned: u32, current: Option<u32>, what: &str) -> DesktopError {
    DesktopError::Unavailable(format!(
        "workspace scope: refusing to {what} outside pinned desktop {pinned} (current desktop {})",
        current.map_or_else(|| "unknown".into(), |c| c.to_string())
    ))
}

impl X11Desktop {
    fn root_cardinal(&self, atom_name: &[u8]) -> Option<u32> {
        let atom = self
            .conn
            .intern_atom(true, atom_name)
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == x11rb::NONE {
            return None;
        }
        let reply = self
            .conn
            .get_property(false, self.root, atom, AtomEnum::CARDINAL, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        if reply.format != 32 {
            return None;
        }
        parse_cardinal(&reply.value)
    }

    pub fn workspace_status(&self) -> WorkspaceStatus {
        let names = (|| {
            let atom = self
                .conn
                .intern_atom(true, b"_NET_DESKTOP_NAMES")
                .ok()?
                .reply()
                .ok()?
                .atom;
            if atom == x11rb::NONE {
                return None;
            }
            let reply = self
                .conn
                .get_property(false, self.root, atom, AtomEnum::ANY, 0, 4096)
                .ok()?
                .reply()
                .ok()?;
            Some(parse_desktop_names(&reply.value))
        })()
        .unwrap_or_default();
        WorkspaceStatus {
            current: self.root_cardinal(b"_NET_CURRENT_DESKTOP"),
            count: self.root_cardinal(b"_NET_NUMBER_OF_DESKTOPS"),
            names,
            pinned: self.pinned_desktop,
        }
    }

    pub(super) fn window_desktop(&self, window: Window) -> Option<u32> {
        let atom = self
            .conn
            .intern_atom(true, b"_NET_WM_DESKTOP")
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == x11rb::NONE {
            return None;
        }
        let reply = self
            .conn
            .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        if reply.format != 32 {
            return None;
        }
        parse_cardinal(&reply.value)
    }

    /// EWMH switch request to the window manager; verify it took effect.
    pub(super) fn switch_desktop(&self, target: u32) -> Result<(), DesktopError> {
        use x11rb::protocol::xproto::{ClientMessageData, ClientMessageEvent, EventMask};
        let atom = self
            .conn
            .intern_atom(false, b"_NET_CURRENT_DESKTOP")
            .map_err(backend)?
            .reply()
            .map_err(backend)?
            .atom;
        let event = ClientMessageEvent::new(
            32,
            self.root,
            atom,
            ClientMessageData::from([target, x11rb::CURRENT_TIME, 0, 0, 0]),
        );
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )
            .map_err(backend)?;
        self.conn.flush().map_err(backend)?;
        for _ in 0..50 {
            if self.root_cardinal(b"_NET_CURRENT_DESKTOP") == Some(target) {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Err(DesktopError::Unavailable(format!(
            "workspace scope: window manager did not switch to desktop {target} (current desktop {})",
            self.root_cardinal(b"_NET_CURRENT_DESKTOP")
                .map_or_else(|| "unknown".into(), |c| c.to_string())
        )))
    }

    /// Observe gate: never switch to observe; refuse outside pinned.
    pub(super) fn workspace_gate_observe(&self) -> Result<(), DesktopError> {
        let Some(pinned) = self.pinned_desktop else {
            return Ok(());
        };
        let current = self.root_cardinal(b"_NET_CURRENT_DESKTOP");
        if current == Some(pinned) {
            Ok(())
        } else {
            Err(refuse_outside(pinned, current, "observe"))
        }
    }

    /// Act gate: switch to pinned only to act. Returns the previous
    /// desktop to restore afterwards, when a switch happened.
    pub(super) fn workspace_before_act(&self) -> Result<Option<u32>, DesktopError> {
        let Some(pinned) = self.pinned_desktop else {
            return Ok(None);
        };
        let current = self.root_cardinal(b"_NET_CURRENT_DESKTOP");
        match current {
            Some(current) if current == pinned => Ok(None),
            Some(current) => {
                // Warn before switching: the HUD pill already shows the
                // agent is running; log + brief delay so the switch is
                // never a surprise. Overlay text is not wired here.
                tracing::warn!(
                    target: "deskdive::desktop::x11",
                    from = current,
                    to = pinned,
                    "workspace scope: switching desktop to act on pinned desktop"
                );
                std::thread::sleep(std::time::Duration::from_millis(750));
                // Handover wins: if the user moved meanwhile, re-read and
                // only switch from where they actually are now; if they
                // arrived on the pinned desktop themselves, no return.
                let now = self.root_cardinal(b"_NET_CURRENT_DESKTOP");
                match now {
                    Some(now) if now == pinned => Ok(None),
                    Some(now) => {
                        self.switch_desktop(pinned)?;
                        Ok(Some(now))
                    }
                    None => Err(refuse_outside(pinned, None, "act")),
                }
            }
            None => Err(refuse_outside(pinned, None, "act")),
        }
    }

    /// Return to the previous desktop after acting, unless the user
    /// has already moved (their move wins; never yank them back).
    pub(super) fn workspace_after_act(&self, previous: Option<u32>) {
        let (Some(previous), Some(pinned)) = (previous, self.pinned_desktop) else {
            return;
        };
        if self.root_cardinal(b"_NET_CURRENT_DESKTOP") == Some(pinned) {
            if let Err(error) = self.switch_desktop(previous) {
                tracing::warn!(
                    target: "deskdive::desktop::x11",
                    %error,
                    "workspace scope: could not return to previous desktop"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cardinal_and_names() {
        assert_eq!(parse_cardinal(&3u32.to_le_bytes()), Some(3));
        assert_eq!(parse_cardinal(&[]), None);
        assert_eq!(
            parse_desktop_names(b"one\0two\0agent\0"),
            vec!["one", "two", "agent"]
        );
        assert!(parse_desktop_names(b"").is_empty());
    }

    #[test]
    fn resolves_pinned_by_index_name_and_conflict() {
        let names = vec!["one".to_string(), "agent".to_string()];
        assert_eq!(resolve_pinned(Some(1), None, &names).unwrap(), Some(1));
        assert_eq!(
            resolve_pinned(None, Some("agent"), &names).unwrap(),
            Some(1)
        );
        assert_eq!(resolve_pinned(None, None, &names).unwrap(), None);
        assert!(resolve_pinned(Some(0), Some("agent"), &names).is_err());
        assert!(resolve_pinned(None, Some("missing"), &names).is_err());
    }

    #[test]
    fn scope_fails_closed_when_pinned() {
        assert!(in_scope(None, None));
        assert!(in_scope(Some(2), Some(2)));
        assert!(in_scope(Some(2), Some(STICKY)));
        assert!(!in_scope(Some(2), Some(0)));
        assert!(!in_scope(Some(2), None));
    }

    #[test]
    fn refusal_names_desktops() {
        let error = refuse_outside(3, Some(0), "observe").to_string();
        assert!(error.contains("pinned desktop 3"), "{error}");
        assert!(error.contains("current desktop 0"), "{error}");
    }
}
