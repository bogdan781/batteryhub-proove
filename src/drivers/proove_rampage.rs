//! Proove Gaming Rampage keyboard on its 2.4 GHz receiver `056D:C077`.
//!
//! Protocol read from two USBPcap captures of Proove's own utility talking to the receiver (the
//! keyboard showed 56 % on battery in one and 53 % on the charging cable in the other). The utility
//! polls the receiver every 3 seconds on a vendor collection with 64-byte reports, report id 06:
//!
//!   request  06 1F 00 00 00 00 ...            (all other bytes zero)
//!   reply    06 1F 00 00 00 CK 00 55 LL CH ...
//!            LL = level in percent, CH = 1 while the keyboard charges, else 0
//!            CK = (1F + 00 + 55 + LL + CH) mod 256, true in all 13 replies captured
//!
//! Only this one query is written, the same bytes the utility sends. It goes only to a collection
//! whose descriptor has report id 06 in both directions. Other keyboards share the id `056D:C077`
//! (the README lists a "T87" there), so the keyboard is listed only once the receiver has answered
//! in this layout; a receiver that never does is left alone for 30 minutes at a time.
//!
//! Not known from the captures (so guessed conservatively): what the receiver answers while the
//! keyboard is off. A level of 0 that is not charging, a reply in another layout and no reply at
//! all all show the keyboard as switched off, dimmed with its last level.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::hid::HidDev;

const VID: u16 = 0x056D;
const PID: u16 = 0xC077;
const REPORT_ID: u8 = 0x06;
const LEN: usize = 64;
const REPLY_MS: u64 = 1000;
/// A receiver that has never answered is asked again only this much later.
const ASK_AGAIN: Duration = Duration::from_secs(30 * 60);

struct State {
    /// The receiver has answered in the known layout at least once since BatteryHub started.
    answered: bool,
    /// When it last stayed silent without ever having answered.
    silent_since: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { answered: false, silent_since: None });

#[derive(Debug, PartialEq)]
pub enum Reply {
    /// level, charging
    Battery(i32, bool),
    /// The receiver answered, but the keyboard is off or not linked.
    Off,
}

/// A reply (report id included): `06 1F .. .. .. CK 00 55 LL CH`.
pub fn parse(r: &[u8]) -> Option<Reply> {
    if r.len() < 10 || r[0] != REPORT_ID || r[1] != 0x1F || r[7] != 0x55 {
        return None; // not this answer (for example the request read back)
    }
    let (level, charging) = (r[8], r[9]);
    if level > 100 || charging > 1 {
        return None;
    }
    if level == 0 && charging == 0 {
        return Some(Reply::Off);
    }
    Some(Reply::Battery(level as i32, charging == 1))
}

/// Whether to leave the receiver alone for now: it never answered and was asked a short while ago.
fn resting(state: &State, now: Instant) -> bool {
    !state.answered && state.silent_since.is_some_and(|t| now.duration_since(t) < ASK_AGAIN)
}

pub fn poll(ctx: &mut PollContext) {
    if ctx.is_claimed(VID, PID) {
        return;
    }
    if resting(&STATE.lock().unwrap_or_else(|e| e.into_inner()), Instant::now()) {
        return;
    }
    // Vendor-defined collections with 64-byte reports; the descriptor check below picks the one
    // that has report id 06.
    let colls = ctx.find(VID, PID, |c| c.page() >= 0xFF00 && c.in_len() as usize == LEN && c.out_len() as usize == LEN);
    if colls.is_empty() {
        return;
    }
    let mut reply = None;
    for c in &colls {
        let Some(d) = HidDev::open(c) else { continue };
        if !d.supports_io_report(REPORT_ID) {
            continue;
        }
        reply = d.ask(&[REPORT_ID, 0x1F], REPLY_MS, parse);
        if reply.is_some() {
            break;
        }
    }
    {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if reply.is_some() {
            st.answered = true;
        } else if !st.answered {
            st.silent_since = Some(Instant::now());
            return; // never answered in this layout: not listed
        }
    }
    let base = DeviceStatus {
        key: "proove:rampage".into(),
        name: "Proove Gaming Rampage".into(),
        kind: DeviceKind::Keyboard,
        via: "2.4 GHz receiver".into(),
        hw: Some((VID, PID)),
        ..Default::default()
    };
    let s = match reply {
        Some(Reply::Battery(percent, charging)) => DeviceStatus { percent, charging, full: charging && percent >= 100, ..base },
        Some(Reply::Off) | None => DeviceStatus { connected: false, ..base },
    };
    ctx.add(s, VID, PID);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(head: &[u8]) -> Vec<u8> {
        let mut v = head.to_vec();
        v.resize(LEN, 0);
        v
    }

    #[test]
    fn replies_from_the_captures() {
        // First capture, keyboard on battery: 57 % then 56 %.
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0xAD, 0, 0x55, 0x39, 0x00])), Some(Reply::Battery(57, false)));
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0xAC, 0, 0x55, 0x38, 0x00])), Some(Reply::Battery(56, false)));
        // Second capture, on the charging cable: 52 % then 53 %.
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0xA9, 0, 0x55, 0x34, 0x01])), Some(Reply::Battery(52, true)));
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0xAA, 0, 0x55, 0x35, 0x01])), Some(Reply::Battery(53, true)));
    }

    #[test]
    fn checksum_of_the_captured_replies() {
        for r in [[0xADu8, 0x39, 0x00], [0xAC, 0x38, 0x00], [0xA9, 0x34, 0x01], [0xAA, 0x35, 0x01]] {
            assert_eq!(0x1Fu8.wrapping_add(0x55).wrapping_add(r[1]).wrapping_add(r[2]), r[0]);
        }
    }

    #[test]
    fn other_frames_are_not_taken_for_an_answer() {
        assert_eq!(parse(&frame(&[0x06, 0x1F])), None); // the request read back
        assert_eq!(parse(&frame(&[0x06, 0x10, 0, 0, 0, 0x65, 0, 0x55])), None); // another command's answer
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0, 0, 0x55, 101, 0])), None); // level out of range
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0, 0, 0x55, 50, 2])), None); // unknown charging flag
        assert_eq!(parse(&[0x06, 0x1F, 0, 0, 0, 0, 0, 0x55, 50]), None); // too short
    }

    #[test]
    fn zero_percent_off_battery_is_the_keyboard_being_off() {
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0x74, 0, 0x55, 0, 0])), Some(Reply::Off));
        assert_eq!(parse(&frame(&[0x06, 0x1F, 0, 0, 0, 0x75, 0, 0x55, 0, 1])), Some(Reply::Battery(0, true)));
    }

    #[test]
    fn silent_receiver_rests() {
        let t = Instant::now();
        let silent = State { answered: false, silent_since: Some(t) };
        assert!(!resting(&State { answered: false, silent_since: None }, t)); // never asked
        assert!(!resting(&State { answered: true, silent_since: Some(t) }, t)); // has answered
        assert!(resting(&silent, t + Duration::from_secs(60)));
        assert!(!resting(&silent, t + ASK_AGAIN));
    }
}
