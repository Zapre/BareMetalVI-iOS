//! What is on the cable right now.

use std::time::{Duration, Instant};

use crate::apps::{self, App};
use crate::lockdown::Lockdown;
use crate::notes::note;
use crate::phone::{Fault, Listed, Phone};
use crate::plist::Value;
use crate::trouble::Trouble;
use crate::wire::Patience;
use crate::{PhoneInfo, Seen, Service, mux};

/// [`look()`] has two seconds, and the computer may be busy.
const GLANCE: Duration = Duration::from_millis(1700);

/// How long [`look()`] takes at the most. The tests with the made-up phone may have other ideas: see
/// `made_up::hurry`.
fn glance() -> Duration {
    #[cfg(feature = "made-up")]
    if let Some(quiet) = crate::made_up::hurried() {
        return quiet;
    }
    GLANCE
}

/// One phone, as far as it lets us in.
enum Met {
    /// The app is there.
    Ready(Box<(Phone, App, Lockdown, PhoneInfo)>),
    NoApp(PhoneInfo),
    /// Locked, not trusted, pulled out, or something that does not fit.
    Not(Trouble),
}

impl Met {
    /// Of several phones the one that is furthest counts.
    fn rank(&self) -> u32 {
        match self {
            Met::Ready(_) => 0,
            Met::NoApp(_) => 1,
            Met::Not(Trouble::Locked) => 2,
            Met::Not(Trouble::NotTrusted) => 3,
            Met::Not(_) => 4,
        }
    }
}

/// Looks what is on the cable. The answer is there within two seconds, so this can be called every two seconds. A
/// phone that has not said enough by then counts as not there; the next call asks it again.
///
/// Only phones on a cable count, never one the computer knows over the network. `bundles` are the ids of the app,
/// the newest first; if nobody has one of them, the app is found by its name: see [`PhoneInfo::bundle`]. While a file is on its way there is no
/// need to call this.
pub fn look(service: &Service, bundles: &[&str]) -> Seen {
    match nearest(service, bundles, true, glance()) {
        Ok(Some(Met::Ready(all))) => Seen::Ready(all.3),
        Ok(Some(Met::NoApp(info))) => Seen::NoApp(info),
        Ok(Some(Met::Not(Trouble::Locked))) => Seen::Locked,
        Ok(Some(Met::Not(Trouble::NotTrusted))) => Seen::NotTrusted,
        Err(_) => Seen::NoService,
        Ok(_) => Seen::NoPhone,
    }
}

/// The phone with the app on it, for [`crate::Docs`]. One that is locked will do, as long as it lets us in.
pub(crate) fn find(
    service: &Service,
    bundles: &[&str],
    quiet: Duration,
) -> Result<(Phone, App, Lockdown), Trouble> {
    match nearest(service, bundles, false, quiet)? {
        Some(Met::Ready(all)) => Ok((all.0, all.1, all.2)),
        Some(Met::NoApp(_)) => Err(Trouble::NoApp),
        Some(Met::Not(trouble)) => Err(trouble),
        None => Err(Trouble::Unplugged),
    }
}

/// `Err`: Apple's service is not there or says nothing.
fn nearest(
    service: &Service,
    bundles: &[&str],
    unlocked: bool,
    time: Duration,
) -> Result<Option<Met>, Trouble> {
    let until = Instant::now() + time;
    let patience = &mut Patience::new(time).until(until);
    let phones = mux::phones(service, patience).map_err(|fault| match fault {
        Fault::Is(trouble) => trouble,
        Fault::Broken(why) => {
            note(format!("Apple's service: {}", why.why()));
            Trouble::NoService
        }
    })?;
    let (mut best, mut others): (Option<Met>, _) = (None, phones.len() as u32);
    for listed in phones {
        // One that says nothing must not use up the time of the next.
        let share = until.saturating_duration_since(Instant::now()) / others;
        others -= 1;
        let patience = &mut Patience::new(share).until(Instant::now() + share);
        let met = meet(service, listed, bundles, unlocked, patience).unwrap_or_else(|fault| {
            Met::Not(match fault {
                Fault::Is(trouble) => trouble,
                Fault::Broken(why) => {
                    note(format!("a phone on the cable: {}", why.why()));
                    Trouble::silent()
                }
            })
        });
        if best.as_ref().is_none_or(|best| met.rank() < best.rank()) {
            best = Some(met);
        }
        if matches!(best, Some(Met::Ready(_))) {
            break;
        }
    }
    Ok(best)
}

fn meet(
    service: &Service,
    listed: Listed,
    bundles: &[&str],
    unlocked: bool,
    patience: &mut Patience,
) -> Result<Met, Fault> {
    let Some(pairing) = mux::pairing(service, &listed, patience)? else {
        return Ok(Met::Not(Trouble::NotTrusted));
    };
    let phone = Phone {
        service: *service,
        listed,
        pairing,
    };
    let mut door = Lockdown::open(&phone, patience)?;
    if unlocked && door.locked(patience)? {
        return Ok(Met::Not(Trouble::Locked));
    }
    let name = door.value("", "DeviceName", patience)?;
    let total = door.value("com.apple.disk_usage", "TotalDiskCapacity", patience)?;
    let mut info = PhoneInfo {
        name: name
            .as_ref()
            .and_then(Value::text)
            .unwrap_or("iPhone")
            .to_owned(),
        ios: door.ios.clone(),
        total: total.as_ref().and_then(Value::number).unwrap_or(0),
        free: door.free(patience)?.unwrap_or(0),
        mark: phone.listed.mark(),
        app_build: None,
        bundle: None,
    };
    let Some(app) = apps::find(&phone, &mut door, bundles, patience)? else {
        return Ok(Met::NoApp(info));
    };
    info.app_build = app.build.clone();
    info.bundle = Some(app.id.clone());
    Ok(Met::Ready(Box::new((phone, app, door, info))))
}
