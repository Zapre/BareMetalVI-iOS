//! Apple's service on this computer (`usbmuxd` in its own words): which phones are there, what was agreed on when
//! somebody tapped "Trust", and lines to the ports of a phone.
//!
//! A message is sixteen bytes, four numbers with the lowest byte first: the length of all of it, the form (1: a
//! property list), what it is (8: a request; the answer has another number, which tells nothing) and a number
//! that comes back with the answer. Then the property list. Every question here gets a line of its own.

use crate::Service;
use crate::notes::note;
use crate::phone::{Fault, Listed, Pairing, Phone};
use crate::plist::{Value, dict};
use crate::trouble::Trouble;
use crate::wire::{Patience, Wire};

const HEAD: usize = 16;
const FORM: u32 = 1;
const REQUEST: u32 = 8;
const NUMBER: u32 = 1;
/// A longer answer is none. A list of phones or a pairing has some thousand bytes.
const LONGEST: usize = 4 << 20;

/// Asks one question. The line comes back too: after `Connect` it is the line to the phone.
fn ask(
    service: &Service,
    kind: &str,
    more: &[(&str, Value)],
    patience: &mut Patience,
) -> Result<(Wire, Value), Fault> {
    let mut wire = Wire::to(service.address, patience).map_err(|e| {
        note(format!("Apple's service: {}", e.why()));
        Trouble::NoService
    })?;
    let mut message = dict([
        ("MessageType", kind.into()),
        ("ClientVersionString", "baremetal-cable".into()),
        ("ProgName", "BareMetal VI Setup".into()),
        ("kLibUSBMuxVersion", 3u64.into()),
    ]);
    for (key, value) in more {
        message = message.with(key, value.clone());
    }
    let body = message.xml();
    let head = [(HEAD + body.len()) as u32, FORM, REQUEST, NUMBER];
    wire.send(&head.map(u32::to_le_bytes).concat())?;
    wire.send(&body)?;
    wire.need(HEAD, patience)?;
    let head = wire.take(HEAD);
    let length = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if !(HEAD..=LONGEST).contains(&length) {
        note(format!(
            "Apple's service: an answer of {length} bytes to {kind}"
        ));
        return Err(Trouble::odd().into());
    }
    wire.need(length - HEAD, patience)?;
    let answer = Value::read(&wire.take(length - HEAD)).ok_or_else(|| {
        note(format!("Apple's service: no property list to {kind}"));
        Trouble::odd()
    })?;
    Ok((wire, answer))
}

/// The phones on a cable. Those the service knows over the network only are left out.
pub(crate) fn phones(service: &Service, patience: &mut Patience) -> Result<Vec<Listed>, Fault> {
    let (_, answer) = ask(service, "ListDevices", &[], patience)?;
    let Some(all) = answer.get("DeviceList") else {
        note("Apple's service: no list of phones");
        return Err(Trouble::NoService.into());
    };
    let phone = |entry: &Value| {
        let about = entry.get("Properties")?;
        let device = entry.get("DeviceID").or(about.get("DeviceID"))?.number()?;
        let serial = about.word("SerialNumber")?.to_owned();
        (about.word("ConnectionType") == Some("USB")).then_some(Listed { device, serial })
    };
    Ok(all.list().iter().filter_map(phone).collect())
}

/// What this computer and the phone agreed on. `None`: they never did, or it is of no use.
pub(crate) fn pairing(
    service: &Service,
    listed: &Listed,
    patience: &mut Patience,
) -> Result<Option<Pairing>, Fault> {
    let who = ("PairRecordID", listed.serial.as_str().into());
    let (_, answer) = ask(service, "ReadPairRecord", &[who], patience)?;
    let Some(record) = answer.get("PairRecordData").and_then(Value::data) else {
        return Ok(None);
    };
    let read = Value::read(record).ok_or_else(|| "no property list".to_owned());
    match read.and_then(|record| Pairing::read(&record)) {
        Ok(pairing) => Ok(Some(pairing)),
        Err(why) => {
            note(format!("the pairing is of no use: {why}"));
            Ok(None)
        }
    }
}

/// A line to a port of the phone. `None`: nobody listens there.
pub(crate) fn line(
    phone: &Phone,
    port: u16,
    patience: &mut Patience,
) -> Result<Option<Wire>, Fault> {
    let to = [
        ("DeviceID", phone.listed.device.into()),
        // With its two bytes swapped, as a network has them.
        ("PortNumber", u64::from(port.swap_bytes()).into()),
    ];
    let (wire, answer) = ask(&phone.service, "Connect", &to, patience)?;
    match answer.get("Number").and_then(Value::number) {
        Some(0) => Ok(Some(wire)),
        // It knows no such phone: the cable was pulled out.
        Some(2) => Err(Trouble::Unplugged.into()),
        Some(3) => Ok(None),
        other => {
            note(format!(
                "Apple's service: no line to port {port} ({other:?})"
            ));
            Err(Trouble::odd().into())
        }
    }
}
