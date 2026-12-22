//! Permissions: what the user lets each package do, as plain functions.
//!
//! A Cell's grants say which Functions it *asks* to call; the model chooses
//! them. This module holds what the *user* allows, per package, and every
//! Function call goes through it (`function::Registry::call`), whoever
//! makes it: the Generator, a Cell, or an outside caller. The idea comes
//! from GrapheneOS (docs/prior-art.md): an existing app gets no privilege by
//! default, the user decides at the moment of use, and a decision can be
//! taken back at any time, with effect on the very next call.
//!
//! - gen's own packages (device Functions and generated Cells) run unless
//!   the user revoked them.
//! - An app's package (an AppFunction behind the external provider) runs
//!   only after the user allowed it, always or only this time.
//! - So does a sensor's (the camera): a device Function, but one that sees
//!   the world around the user (GrapheneOS asks for sensors too).
//! - So does every server gen connects to, each by itself
//!   (kernel/src/https.rs): what a request says leaves the device.
//! - Only an answer the user tapped on the system surface can allow
//!   anything. The model draws every other surface and can only revoke.
//!
//! Everything here is pure and generic over the package name, so the same
//! source compiles on the host, where the harnesses at the bottom are
//! model-checked with Kani (see `verify/`).

use alloc::vec::Vec;

/// The surface gen draws for itself (permission prompts, contracts). The
/// model may not create, change or delete any surface whose id starts with
/// `SYSTEM_PREFIX`, so a tap on it is the user's, not the model's.
pub const SYSTEM_SURFACE: &str = "gen.system";
pub const SYSTEM_PREFIX: &str = "gen.";

/// The package of the permission Functions themselves. It cannot be
/// revoked: the user must always be able to see and change permissions.
pub const PERMISSIONS: &str = "permissions";

/// Action names on the permission prompt.
pub const ALLOW: &str = "gen_permission_allow";
pub const ALLOW_ONCE: &str = "gen_permission_once";
pub const DENY: &str = "gen_permission_deny";

/// Is `surface_id` one only gen may draw?
pub fn is_system_surface(surface_id: &str) -> bool {
    surface_id.starts_with(SYSTEM_PREFIX)
}

/// Who implements a Function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Ships with the core (device Functions).
    Core,
    /// A Cell gen generated.
    Generated,
    /// An existing app's AppFunction, run outside gen.
    App,
    /// A device Function that reads a sensor (`SENSORS`).
    Sensor,
    /// A connection to one server. Its package is the server's origin,
    /// `https://host`, so the user answers for each server by itself.
    Network,
}

/// gen's own packages that read a sensor, or what reaches the user, such
/// as their notifications: they ask the user first, like an app.
pub const SENSORS: [&str; 2] = ["camera", "notifications"];

/// The kind of a device Function of `package`.
pub fn device_kind(package: &str) -> Kind {
    if SENSORS.contains(&package) { Kind::Sensor } else { Kind::Core }
}

/// Does this kind wait for the user's yes before its first call?
pub fn asks_first(kind: Kind) -> bool {
    matches!(kind, Kind::App | Kind::Sensor | Kind::Network)
}

/// What may happen to a call right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Run,
    /// Ask the user first; until then the call fails.
    Ask,
    /// The user said no; the call fails without reaching the package.
    Denied,
}

/// What the user tapped on the permission prompt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Allow,
    AllowOnce,
    Deny,
}

/// An answer the user gave on the system surface. It can only be made by
/// `answer`, which checks where the tap came from.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Answer<P> {
    package: P,
    choice: Choice,
}

impl<P> Answer<P> {
    pub fn choice(&self) -> Choice {
        self.choice
    }
}

/// Turn a tap into an answer about `pending`, the package the prompt on
/// screen asks about. Taps on any other surface, or on anything but the
/// three buttons, are not answers.
pub fn answer<P>(surface_id: &str, action: &str, pending: P) -> Option<Answer<P>> {
    if surface_id != SYSTEM_SURFACE {
        return None;
    }
    let choice = match action {
        ALLOW => Choice::Allow,
        ALLOW_ONCE => Choice::AllowOnce,
        DENY => Choice::Deny,
        _ => return None,
    };
    Some(Answer { package: pending, choice })
}

/// Where one package stands. All of the policy's logic is in the four
/// functions on `Entry` below; `Policy` only keeps one per package, so the
/// Kani harnesses check these functions and a host test checks that
/// `Policy` changes only the package an event names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    /// Nobody asked the user yet.
    Unset,
    Allowed,
    /// Allowed for the request being answered now.
    Once,
    Denied,
}

impl Entry {
    pub fn verdict(self, kind: Kind, permissions: bool) -> Verdict {
        if permissions && kind == Kind::Core {
            return Verdict::Run;
        }
        match (self, kind) {
            (Entry::Denied, _) => Verdict::Denied,
            (Entry::Allowed | Entry::Once, _) => Verdict::Run,
            (Entry::Unset, Kind::Core | Kind::Generated) => Verdict::Run,
            (Entry::Unset, Kind::App | Kind::Sensor | Kind::Network) => Verdict::Ask,
        }
    }

    /// The user answered on the system surface. The only way to allow.
    pub fn answered(self, choice: Choice) -> Entry {
        match choice {
            Choice::Allow => Entry::Allowed,
            Choice::AllowOnce => Entry::Once,
            Choice::Deny => Entry::Denied,
        }
    }

    /// Anyone, the model included, took the package's rights back.
    pub fn revoked(self) -> Entry {
        Entry::Denied
    }

    /// The request was answered: "only this time" is over.
    pub fn request_ended(self) -> Entry {
        match self {
            Entry::Once => Entry::Unset,
            other => other,
        }
    }
}

/// The user's decisions, one `Entry` per package that has one. `P` is the
/// package name (`String` in the kernel).
#[derive(Clone, Debug)]
pub struct Policy<P> {
    entries: Vec<(P, Entry)>,
}

impl<P: PartialEq + Clone> Policy<P> {
    pub const fn new() -> Self {
        Policy { entries: Vec::new() }
    }

    pub fn entry(&self, package: &P) -> Entry {
        self.entries.iter().find(|(p, _)| p == package).map_or(Entry::Unset, |(_, e)| *e)
    }

    fn set(&mut self, package: P, entry: Entry) {
        self.entries.retain(|(p, _)| *p != package);
        if entry != Entry::Unset {
            self.entries.push((package, entry));
        }
    }

    /// May a Function of `package`, implemented as `kind`, run now?
    /// `permissions` says whether `package` is the permissions package.
    pub fn verdict(&self, package: &P, kind: Kind, permissions: bool) -> Verdict {
        self.entry(package).verdict(kind, permissions)
    }

    /// Record what the user tapped. This is the only way to allow anything.
    pub fn record(&mut self, answer: Answer<P>) {
        let entry = self.entry(&answer.package).answered(answer.choice);
        self.set(answer.package, entry);
    }

    /// Take back whatever `package` was allowed: its next call is denied
    /// until the user allows it again on the system surface.
    pub fn revoke(&mut self, package: &P) {
        let entry = self.entry(package).revoked();
        self.set(package.clone(), entry);
    }

    /// The user's request is answered: "only this time" ends here.
    pub fn end_request(&mut self) {
        for (_, e) in self.entries.iter_mut() {
            *e = e.request_ended();
        }
        self.entries.retain(|(_, e)| *e != Entry::Unset);
    }

    /// Packages with a standing decision, for the Store and `permissions#list`.
    pub fn with(&self, entry: Entry) -> Vec<P> {
        self.entries.iter().filter(|(_, e)| *e == entry).map(|(p, _)| p.clone()).collect()
    }

    /// Restore standing decisions saved by an earlier boot. A package in
    /// both lists counts as denied.
    pub fn restore(allowed: Vec<P>, denied: Vec<P>) -> Self {
        let mut policy = Policy::new();
        for p in allowed {
            policy.set(p, Entry::Allowed);
        }
        for p in denied {
            policy.set(p, Entry::Denied);
        }
        policy
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    const SURFACES: [&str; 5] = [SYSTEM_SURFACE, "main", "gen.systemx", "gen.system ", ""];
    const ACTIONS: [&str; 5] = [ALLOW, ALLOW_ONCE, DENY, "gen_permission_allow ", "home"];

    fn any_kind() -> Kind {
        match kani::any::<u8>() % 5 {
            0 => Kind::Core,
            1 => Kind::Generated,
            2 => Kind::Sensor,
            3 => Kind::Network,
            _ => Kind::App,
        }
    }

    fn any_choice() -> Choice {
        match kani::any::<u8>() % 3 {
            0 => Choice::Allow,
            1 => Choice::AllowOnce,
            _ => Choice::Deny,
        }
    }

    /// One thing that can happen to a package between two calls: the user
    /// answers a prompt about it (by `only_system_taps_answer`, nothing
    /// else is an answer), anyone revokes it, a request ends, or something
    /// happens to another package (nothing changes). Returns the new entry
    /// and whether the user allowed the package.
    fn any_step(entry: Entry) -> (Entry, bool) {
        match kani::any::<u8>() % 4 {
            0 => {
                let choice = any_choice();
                (entry.answered(choice), choice != Choice::Deny)
            }
            1 => (entry.revoked(), false),
            2 => (entry.request_ended(), false),
            _ => (entry, false),
        }
    }

    /// Only a tap on the system surface, on one of its three buttons, is an
    /// answer, and it is about the package the prompt asked about. The
    /// strings are few, so every pair is checked.
    #[kani::proof]
    #[kani::unwind(24)] // memcmp over the longest action name
    fn only_system_taps_answer() {
        let pending: u8 = kani::any();
        let mut answers = 0;
        for surface in SURFACES {
            for action in ACTIONS {
                let button = action == ALLOW || action == ALLOW_ONCE || action == DENY;
                match answer(surface, action, pending) {
                    Some(a) => {
                        answers += 1;
                        assert!(surface == SYSTEM_SURFACE && button);
                        assert!(a.package == pending);
                    }
                    None => assert!(surface != SYSTEM_SURFACE || !button),
                }
            }
        }
        kani::cover!(answers == 3);
    }

    /// An app's or a sensor's Function never runs, and no server is reached, unless the user allowed
    /// its package on the system surface, whatever else happened before:
    /// other packages' prompts, revocations, requests ending. Starts from a
    /// new device.
    #[kani::proof]
    #[kani::unwind(6)]
    fn apps_run_only_with_the_users_yes() {
        let mut entry = Entry::Unset;
        let mut user_allowed = false;
        for _ in 0..4 {
            let (next, allowed) = any_step(entry);
            entry = next;
            user_allowed |= allowed;
        }
        let permissions: bool = kani::any();
        let kind = any_kind();
        kani::assume(asks_first(kind));
        let verdict = entry.verdict(kind, permissions);
        kani::cover!(verdict == Verdict::Run && kind == Kind::Sensor);
        kani::cover!(verdict == Verdict::Run && kind == Kind::Network);
        kani::cover!(verdict == Verdict::Ask);
        kani::cover!(verdict == Verdict::Denied);
        if verdict == Verdict::Run {
            assert!(user_allowed);
        }
    }

    /// A revocation takes effect on the very next call, for every kind of
    /// Function, from any state, and lasts until the user allows the
    /// package again on the system surface. The permissions package's own
    /// Functions cannot be revoked.
    #[kani::proof]
    #[kani::unwind(6)]
    fn revoking_is_immediate_and_sticks() {
        let start: Entry = match kani::any::<u8>() % 4 {
            0 => Entry::Unset,
            1 => Entry::Allowed,
            2 => Entry::Once,
            _ => Entry::Denied,
        };
        let kind = any_kind();
        let permissions: bool = kani::any();
        let mut entry = start.revoked();
        let mut user_allowed = false;
        for _ in 0..3 {
            let (next, allowed) = any_step(entry);
            // Allowing restarts the question; check up to the first yes.
            if allowed {
                user_allowed = true;
                break;
            }
            entry = next;
        }
        let verdict = entry.verdict(kind, permissions);
        kani::cover!(user_allowed);
        kani::cover!(verdict == Verdict::Denied && kind == Kind::Core);
        if permissions && kind == Kind::Core {
            assert!(verdict == Verdict::Run);
        } else if !user_allowed {
            assert!(verdict == Verdict::Denied);
        }
    }

    /// "Only this time" ends with the request: afterwards the app is asked
    /// about again.
    #[kani::proof]
    fn once_ends_with_the_request() {
        let entry: Entry = match kani::any::<u8>() % 4 {
            0 => Entry::Unset,
            1 => Entry::Allowed,
            2 => Entry::Once,
            _ => Entry::Denied,
        };
        let once = entry.answered(Choice::AllowOnce);
        assert!(once.verdict(Kind::App, false) == Verdict::Run);
        let after = once.request_ended();
        kani::cover!(entry == Entry::Allowed);
        assert!(after.verdict(Kind::App, false) == Verdict::Ask);
    }

    /// On a new device gen's own Functions run, an app's waits for the
    /// user, and nothing is denied yet.
    #[kani::proof]
    fn defaults() {
        let kind = any_kind();
        let permissions: bool = kani::any();
        let verdict = Entry::Unset.verdict(kind, permissions);
        kani::cover!(kind == Kind::Generated);
        kani::cover!(kind == Kind::Sensor && verdict == Verdict::Ask);
        assert!((verdict == Verdict::Run) == !asks_first(kind));
        assert!(verdict != Verdict::Denied);
    }

    /// The camera is a sensor, so it asks first; the clock does not.
    #[kani::proof]
    #[kani::unwind(8)]
    fn the_camera_asks_first() {
        let kind = device_kind("camera");
        kani::cover!(Entry::Unset.verdict(kind, false) == Verdict::Ask, "a new device asks before the first photo");
        assert!(asks_first(kind));
        assert!(!asks_first(device_kind("clock")));
        assert!(!asks_first(device_kind(PERMISSIONS)));
    }
}
