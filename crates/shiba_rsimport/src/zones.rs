//! The names of `chrono-tz`: its zones are constants in modules like `Europe`,
//! and variants like `Europe__Berlin`, which shiba's casing rules refuse.
//! `rs_chrono_tz` has them as `europe::BERLIN` and `Tz::EuropeBerlin`.

use crate::consts::upper;

const AREAS: &[&str] = &[
    "Africa",
    "America",
    "Antarctica",
    "Arctic",
    "Asia",
    "Atlantic",
    "Australia",
    "Brazil",
    "Canada",
    "Chile",
    "Etc",
    "Europe",
    "Indian",
    "Mexico",
    "Pacific",
    "US",
];

/// The modules in `America`.
const INNER: &[&str] = &["Argentina", "Indiana", "Kentucky", "North_Dakota"];

/// What else the crate has at its top.
const OTHERS: &[&str] = &[
    "GapInfo",
    "OffsetComponents",
    "OffsetName",
    "ParseError",
    "Tz",
    "TzOffset",
];

/// `path`, which starts with the crate, with the names of `rs_chrono_tz`: as many
/// as before. `None` when none changes.
pub fn rename(path: &[String]) -> Option<Vec<String>> {
    let names: Vec<&str> = path.iter().map(String::as_str).collect();
    let mut new = path.to_vec();
    match names.as_slice() {
        [_, "Tz", variant, ..] if variant.contains('_') => {
            // A trait's or `Tz`'s own function starts with a small letter.
            if variant.starts_with(|ch: char| ch.is_ascii_uppercase()) {
                new[2] = camel(variant);
            }
        }
        [_, "America", inner, rest @ ..] if INNER.contains(inner) => {
            new[1] = names[1].to_lowercase();
            new[2] = inner.to_lowercase();
            if let Some(zone) = rest.first() {
                new[3] = constant(zone);
            }
        }
        [_, area, rest @ ..] if AREAS.contains(area) => {
            new[1] = area.to_lowercase();
            if let Some(zone) = rest.first() {
                new[2] = constant(zone);
            }
        }
        [_, name, ..] if !OTHERS.contains(name) && name.starts_with(char::is_uppercase) => {
            new[1] = constant(name);
        }
        _ => {}
    }
    (new != path).then_some(new)
}

/// A zone as a constant: `New_York`, `GMTPlus5`, `EST5EDT`.
fn constant(name: &str) -> String {
    if name.contains(|ch: char| ch.is_ascii_lowercase()) {
        upper(name)
    } else {
        name.to_string()
    }
}

/// `America__New_York` as `AmericaNewYork`.
fn camel(name: &str) -> String {
    let mut new = String::new();
    for word in name.split('_') {
        let mut letters = word.chars();
        new.extend(letters.next().map(|ch| ch.to_ascii_uppercase()));
        new.push_str(letters.as_str());
    }
    new
}

#[cfg(test)]
mod tests {
    use super::rename;

    #[test]
    fn zones_have_the_names_of_the_package() {
        for (old, new) in [
            ("Europe::Berlin", "europe::BERLIN"),
            ("Europe", "europe"),
            ("America::New_York", "america::NEW_YORK"),
            ("America::North_Dakota", "america::north_dakota"),
            (
                "America::Argentina::Buenos_Aires",
                "america::argentina::BUENOS_AIRES",
            ),
            ("Etc::GMTPlus5", "etc::GMT_PLUS5"),
            ("Asia::Tokyo::name", "asia::TOKYO::name"),
            ("GBEire", "GB_EIRE"),
            ("Tz::Africa__Dar_es_Salaam", "Tz::AfricaDarEsSalaam"),
            ("Tz::EST5EDT", "Tz::EST5EDT"),
            ("Tz::from_str", "Tz::from_str"),
            ("Tz", "Tz"),
            ("TZ_VARIANTS", "TZ_VARIANTS"),
            ("EST5EDT", "EST5EDT"),
        ] {
            let path: Vec<String> = format!("chrono_tz::{old}")
                .split("::")
                .map(str::to_string)
                .collect();
            let found = rename(&path).unwrap_or(path).join("::");
            assert_eq!(found, format!("chrono_tz::{new}"));
        }
    }
}
