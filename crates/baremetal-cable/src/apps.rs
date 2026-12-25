//! Whether our app is on the phone, and under which id.
//!
//! Somebody who has no account with Apple signs the app with a service, and such a service may give it another
//! id. So the id is asked for first, and if nobody has it, the app is looked for among all that were installed by
//! hand: by an id that has ours in it, then by its name.

use crate::lockdown::{Lockdown, Talk};
use crate::notes::note;
use crate::phone::{Fault, Phone};
use crate::plist::{Value, dict};
use crate::trouble::Trouble;
use crate::wire::Patience;

const SERVICE: &str = "com.apple.mobile.installation_proxy";
/// What the app is called on the phone: in the release, and in the test builds before it.
const NAMES: [&str; 2] = ["BareMetal VI", "BareMetal"];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct App {
    pub id: String,
    pub build: Option<String>,
}

impl App {
    fn read(id: &str, about: &Value) -> App {
        App {
            id: about.word("CFBundleIdentifier").unwrap_or(id).to_owned(),
            build: about.word("CFBundleVersion").map(str::to_owned),
        }
    }
}

fn wanted() -> Value {
    let wanted = [
        "CFBundleIdentifier",
        "CFBundleDisplayName",
        "CFBundleName",
        "CFBundleVersion",
    ];
    Value::List(wanted.map(Value::from).into())
}

/// Looks the app up. `bundles`: its ids, the one of the newest app first.
pub(crate) fn find(
    phone: &Phone,
    door: &mut Lockdown,
    bundles: &[&str],
    patience: &mut Patience,
) -> Result<Option<App>, Fault> {
    let mut list = door.start(phone, SERVICE, patience)?;
    let ask = dict([
        ("Command", "Lookup".into()),
        (
            "ClientOptions",
            dict([
                ("ApplicationType", "Any".into()),
                (
                    "BundleIDs",
                    bundles
                        .iter()
                        .map(|id| (*id).into())
                        .collect::<Vec<Value>>()
                        .into(),
                ),
                ("ReturnAttributes", wanted()),
            ]),
        ),
    ]);
    let answer = list.ask(&ask, patience)?;
    let known = |id: &str| {
        let about = answer.get("LookupResult").and_then(|all| all.get(id));
        about.map(|about| App::read(id, about))
    };
    if let Some(newest) = bundles.first().and_then(|id| known(id)) {
        return Ok(Some(newest));
    }
    // An older app does not count yet: the newest may be there too, under an id that a service has changed.
    let all = installed(&mut list, patience)?;
    let found = best(&all, bundles).map(|about| App::read("", about));
    let found = found.or_else(|| bundles.iter().find_map(|id| known(id)));
    note(match &found {
        Some(_) => "the app has another id on this phone",
        None => "the app is not on this phone",
    });
    Ok(found)
}

/// Every app that did not come with the phone. The list arrives in several messages.
fn installed(list: &mut Talk, patience: &mut Patience) -> Result<Vec<Value>, Fault> {
    let options = [
        ("ApplicationType", "User".into()),
        ("ReturnAttributes", wanted()),
    ];
    list.say(&dict([
        ("Command", "Browse".into()),
        ("ClientOptions", dict(options)),
    ]))?;
    let mut all = Vec::new();
    loop {
        let part = list.hear(patience)?;
        if let Some(error) = part.word("Error") {
            note(format!("the phone: no list of its apps, {error}"));
            return Err(Trouble::odd().into());
        }
        let apps = part.get("CurrentList").map_or(&[][..], Value::list);
        all.extend_from_slice(apps);
        if part.word("Status") == Some("Complete") {
            return Ok(all);
        }
    }
}

/// The app that is ours, if one of them is: the newest by its id, then one with the name of the release, then an
/// older one by its id, then one with the name of the test builds.
fn best<'a>(all: &'a [Value], bundles: &[&str]) -> Option<&'a Value> {
    let rank = |app: &Value| {
        let id = app.word("CFBundleIdentifier")?.to_lowercase();
        let has = |ours: &&str| !ours.is_empty() && has_id(&id, &ours.to_lowercase());
        match bundles.iter().position(has) {
            Some(0) => return Some(0),
            Some(older) => return Some(10 + older),
            None => {}
        }
        // The name under the icon counts first.
        let names = ["CFBundleDisplayName", "CFBundleName"].map(|key| app.word(key));
        let place = |ours: &str| {
            let called = |n: &Option<&str>| n.is_some_and(|n| n.trim().eq_ignore_ascii_case(ours));
            names.iter().position(called)
        };
        let ours = |(n, ours)| place(ours).map(|at| 1 + 100 * n + at);
        NAMES.into_iter().enumerate().find_map(ours)
    };
    let ranked = all.iter().filter_map(|app| Some((rank(app)?, app)));
    ranked.min_by_key(|(rank, _)| *rank).map(|(_, app)| app)
}

/// Whether `id` is ours with something put before or behind it: `X1Y2.org.baremetalvi.ios` or
/// `org.baremetalvi.ios.X1Y2`, but not `org.baremetalvi.ioscope`.
fn has_id(id: &str, ours: &str) -> bool {
    id.match_indices(ours).any(|(at, _)| {
        let cut = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        cut(id[..at].chars().next_back()) && cut(id[at + ours.len()..].chars().next())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, shown: &str, name: &str) -> Value {
        dict([
            ("CFBundleIdentifier", id.into()),
            ("CFBundleDisplayName", shown.into()),
            ("CFBundleName", name.into()),
            ("CFBundleVersion", "7".into()),
        ])
    }

    fn found(all: &[Value]) -> Option<String> {
        best(all, &["org.baremetalvi.app", "org.baremetalvi.ios"]).map(|a| App::read("", a).id)
    }

    /// The set must not go into the app somebody has kept from before.
    #[test]
    fn of_two_of_our_apps_the_newer_one_counts() {
        let old = app("org.baremetalvi.ios", "BareMetal VI", "BareMetal VI");
        for new in [
            "org.baremetalvi.app",
            "X1Y2.org.baremetalvi.app",
            "com.signer.a1",
        ] {
            let new = app(new, "BareMetal VI", "BareMetal VI");
            let id = App::read("", &new).id;
            for all in [[old.clone(), new.clone()], [new, old.clone()]] {
                assert_eq!(found(&all).as_ref(), Some(&id));
            }
        }
        assert_eq!(found(&[old]).as_deref(), Some("org.baremetalvi.ios"));
    }

    #[test]
    fn a_changed_id_is_recognised_by_what_is_left_of_it_or_by_the_name() {
        let others = [
            app("com.example.mail", "Mail", "Mail"),
            app("org.baremetalvi.ioscope", "Scope", "Scope"),
        ];
        assert_eq!(found(&others), None);
        assert_eq!(found(&[]), None);

        let mut all = others.to_vec();
        all.push(app("com.signer.a1", "BareMetal", "BareMetal"));
        assert_eq!(found(&all).as_deref(), Some("com.signer.a1"));
        // The release goes before a test build, whichever comes first.
        all.push(app("com.signer.b2", "baremetal vi ", "Game"));
        assert_eq!(found(&all).as_deref(), Some("com.signer.b2"));
        all.push(app("com.signer.c3", "Game", "BareMetal VI"));
        assert_eq!(found(&all).as_deref(), Some("com.signer.b2"));
        for id in ["Org.BareMetalVI.App.X1Y2Z3", "X1Y2Z3.org.baremetalvi.app"] {
            let mut all = all.clone();
            all.push(app(id, "Anything", "Anything"));
            assert_eq!(found(&all).as_deref(), Some(id));
        }
    }
}
