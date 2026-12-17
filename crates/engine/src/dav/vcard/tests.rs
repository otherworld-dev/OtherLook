use super::*;
use crate::dav::ical::lines::tests::logical_lines;

const NEXTCLOUD: &str = include_str!("../../../tests/fixtures/dav/nextcloud.vcf");
const APPLE: &str = include_str!("../../../tests/fixtures/dav/apple.vcf");
const GOOGLE: &str = include_str!("../../../tests/fixtures/dav/google.vcf");
const OUTLOOK: &str = include_str!("../../../tests/fixtures/dav/outlook.vcf");
const THUNDERBIRD: &str = include_str!("../../../tests/fixtures/dav/thunderbird.vcf");

fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn lv(label: &str, value: &str) -> LabeledValue {
    LabeledValue { label: label.into(), value: value.into() }
}

/// Logical lines of `after` that aren't in `before` and vice versa (ignoring REV).
fn diff(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let a = logical_lines(before, &["REV"]);
    let b = logical_lines(after, &["REV"]);
    let added = b.iter().filter(|l| !a.contains(l)).cloned().collect();
    let removed = a.iter().filter(|l| !b.contains(l)).cloned().collect();
    (added, removed)
}

#[test]
fn dav_vcard_parse_nextcloud() {
    let c = parse(NEXTCLOUD).unwrap();
    assert_eq!(c.uid, "4f2a8c1e-3b6d-4e0a-9c1f-7d8e9a0b1c2d");
    assert_eq!(c.display_name, "Sam O'Example");
    assert_eq!((c.family_name.as_str(), c.given_name.as_str(), c.middle_name.as_str()), ("O'Example", "Sam", "Jane"));
    assert_eq!((c.prefix.as_str(), c.suffix.as_str()), ("Dr.", "PhD"));
    assert_eq!(c.organization, "Example Org Ltd");
    assert_eq!(c.title, "Sample Engineer");
    assert_eq!(c.emails, vec![lv("work", "sam@example.org"), lv("home", "sam.oexample@example.net")]);
    assert_eq!(c.phones, vec![lv("cell", "+44 7700 900123"), lv("work", "+44 20 7946 0958")]);
    assert_eq!(c.addresses.len(), 1);
    let a = &c.addresses[0];
    assert_eq!(a.label, "home");
    assert_eq!(a.street, "12 Example Avenue");
    assert_eq!(a.locality, "Sampletown");
    assert_eq!(a.region, "Example County");
    assert_eq!(a.postcode, "ZZ1 4AP");
    assert_eq!(a.country, "United Kingdom");
    assert_eq!(c.urls, vec![lv("work", "https://example.org")]);
    assert_eq!(c.birthday.as_deref(), Some("1985-04-12"));
    assert_eq!(c.notes, "Met at a sample event, 2024.\nPrefers email; never calls.");
    assert_eq!(c.groups, vec!["Work".to_string(), "Friends".to_string()]);
    let photo = c.photo.unwrap();
    assert!(photo.starts_with("data:image/jpeg;base64,/9j/4AAQ"), "{photo}");
    assert!(photo.ends_with("EBD/"));
    assert!(!photo.contains(' '));
}

#[test]
fn dav_vcard_parse_apple_grouped_labels() {
    let c = parse(APPLE).unwrap();
    assert_eq!(c.display_name, "Johnny Appleseed");
    assert_eq!(c.organization, "Example Inc.");
    assert_eq!(c.emails, vec![lv("other", "johnny@mail.example"), lv("Side project", "jappleseed@example.com")]);
    assert_eq!(c.phones, vec![lv("cell", "(408) 555-0123"), lv("Studio", "+1 408 555 0199")]);
    assert_eq!(c.addresses[0].label, "home");
    assert_eq!(c.urls, vec![lv("HomePage", "https://example.com/johnny")]);
    assert_eq!(c.birthday.as_deref(), Some("--07-04"));
    // A URL-valued photo isn't shown...
    assert_eq!(c.photo, None);
}

#[test]
fn dav_vcard_parse_google() {
    let c = parse(GOOGLE).unwrap();
    assert_eq!(c.display_name, "María José García-López");
    assert_eq!(c.given_name, "María José");
    assert_eq!(c.nickname, "Majo");
    assert_eq!(c.emails[0], lv("home", "majo@home.example"));
    assert_eq!(c.addresses[0].street, "Calle de Alcalá 42, 3º");
    assert_eq!(c.urls, vec![lv("blog", "https://majo.example.es")]);
    assert_eq!(c.birthday.as_deref(), Some("--10-31"));
    assert_eq!(c.groups, vec!["myContacts".to_string(), "Clientes".to_string()]);
    assert_eq!(c.notes, "Multi-line note\nwith a semicolon; and comma, too");
    assert_eq!(c.photo, None);
}

#[test]
fn dav_vcard_parse_outlook_21_quoted_printable() {
    let c = parse(OUTLOOK).unwrap();
    assert_eq!(c.family_name, "Patel");
    assert_eq!(c.given_name, "Raj");
    assert_eq!(c.phones, vec![lv("work", "+44 161 496 0000"), lv("cell", "+44 7700 900456"), lv("fax", "+44 161 496 0001")]);
    assert_eq!(c.emails, vec![lv("other", "raj.patel@contoso.example")]);
    assert_eq!(c.notes, "First line\nSecond line with é accent and a soft break");
    assert_eq!(c.addresses[0].label, "work");
}

#[test]
fn dav_vcard_parse_v4() {
    let c = parse(THUNDERBIRD).unwrap();
    assert_eq!(c.emails, vec![lv("work", "li.wei@example.org")]);
    assert_eq!(c.phones, vec![lv("cell", "+86 138 0013 8000"), lv("work", "+86-10-1234-5678")]);
    assert_eq!(c.birthday.as_deref(), Some("--02-29"));
    assert!(c.photo.unwrap().starts_with("data:image/png;base64,iVBORw0KGgo"));
}

#[test]
fn dav_vcard_round_trip_is_byte_exact() {
    for raw in [NEXTCLOUD, APPLE, GOOGLE, OUTLOOK, THUNDERBIRD] {
        let c = parse(raw).unwrap();
        let out = apply(Some(raw), &c).unwrap();
        assert_eq!(out, crlf(raw), "unchanged contact must not change the card");
    }
}

#[test]
fn dav_vcard_edit_one_email_keeps_everything_else() {
    let mut c = parse(APPLE).unwrap();
    c.emails[1].value = "johnny@newproject.example".into();
    let out = apply(Some(APPLE), &c).unwrap();
    let (added, removed) = diff(APPLE, &out);
    assert_eq!(added, vec!["item2.EMAIL;type=INTERNET:johnny@newproject.example".to_string()]);
    assert_eq!(removed, vec!["item2.EMAIL;type=INTERNET:jappleseed@example.com".to_string()]);
    assert!(out.contains("item2.X-ABLabel:Side project\r\n"));
    assert!(out.contains("PHOTO;VALUE=uri:https://p52-contacts.icloud.com/1234/photo.jpg\r\n"));
    assert!(out.contains("\r\nREV:"), "REV is bumped on change");
    assert_eq!(parse(&out).unwrap().emails[1].value, "johnny@newproject.example");
}

#[test]
fn dav_vcard_remove_entry_drops_its_apple_label() {
    let mut c = parse(APPLE).unwrap();
    c.phones.retain(|p| p.label != "Studio");
    c.addresses.clear();
    let out = apply(Some(APPLE), &c).unwrap();
    assert!(!out.contains("item3."), "{out}");
    assert!(!out.contains("item4."), "{out}");
    assert!(out.contains("item1.X-ABLabel"));
    let back = parse(&out).unwrap();
    assert_eq!(back.phones, vec![lv("cell", "(408) 555-0123")]);
    assert!(back.addresses.is_empty());
}

#[test]
fn dav_vcard_add_entries_after_existing_lines() {
    let mut c = parse(NEXTCLOUD).unwrap();
    c.emails.push(lv("other", "s@example.net"));
    c.phones.push(lv("Assistant", "+44 113 496 0000"));
    let out = apply(Some(NEXTCLOUD), &c).unwrap();
    let ls = logical_lines(&out, &[]);
    let pos = |needle: &str| ls.iter().position(|l| l == needle).unwrap_or_else(|| panic!("{needle} missing in {ls:#?}"));
    assert_eq!(pos("EMAIL;TYPE=OTHER:s@example.net"), pos("EMAIL;TYPE=HOME:sam.oexample@example.net") + 1);
    let tel = pos("item1.TEL:+44 113 496 0000");
    assert_eq!(ls[tel + 1], "item1.X-ABLABEL:Assistant");
    let back = parse(&out).unwrap();
    assert_eq!(back.phones.last().unwrap(), &lv("Assistant", "+44 113 496 0000"));
    assert_eq!(back.emails.len(), 3);
}

#[test]
fn dav_vcard_relabel_keeps_other_params() {
    let mut c = parse(NEXTCLOUD).unwrap();
    c.phones[1].label = "home".into();
    let out = apply(Some(NEXTCLOUD), &c).unwrap();
    let (added, _) = diff(NEXTCLOUD, &out);
    assert_eq!(added, vec!["TEL;TYPE=VOICE,HOME:+44 20 7946 0958".to_string()]);
    // An Apple custom label is changed in its X-ABLabel line.
    let mut a = parse(APPLE).unwrap();
    a.emails[1].label = "Charity".into();
    let out = apply(Some(APPLE), &a).unwrap();
    assert!(out.contains("item2.X-ABLabel:Charity\r\n"), "{out}");
    assert!(out.contains("item2.EMAIL;type=INTERNET:jappleseed@example.com\r\n"));
    // ...and a standard label replaces it with a TYPE.
    a.emails[1].label = "work".into();
    let out = apply(Some(APPLE), &a).unwrap();
    assert!(!out.contains("item2.X-ABLabel"), "{out}");
    assert_eq!(parse(&out).unwrap().emails[1], lv("work", "jappleseed@example.com"));
}

#[test]
fn dav_vcard_photo_none_keeps_empty_removes_new_replaces() {
    let mut c = parse(APPLE).unwrap();
    c.title = "Engineer".into();
    c.photo = None;
    let out = apply(Some(APPLE), &c).unwrap();
    assert!(out.contains("PHOTO;VALUE=uri:https://p52-contacts.icloud.com/1234/photo.jpg"));

    c.photo = Some(String::new());
    let out = apply(Some(APPLE), &c).unwrap();
    assert!(!out.contains("PHOTO"));

    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    c.photo = Some(png.into());
    let out = apply(Some(NEXTCLOUD), &c).unwrap();
    assert!(out.contains("PHOTO;ENCODING=b;TYPE=PNG:iVBORw0KGgo"), "{out}");
    assert_eq!(parse(&out).unwrap().photo.as_deref(), Some(png));
    // 4.0 cards get a data URI.
    let mut t = parse(THUNDERBIRD).unwrap();
    t.photo = Some(png.replace("iVBOR", "iVBOX"));
    let out = apply(Some(THUNDERBIRD), &t).unwrap();
    assert!(out.contains("PHOTO:data:image/png;base64,iVBOX"));
}

#[test]
fn dav_vcard_birthday_forms() {
    for (raw, want) in [
        ("BDAY:19850412", Some("1985-04-12")),
        ("BDAY:1985-04-12", Some("1985-04-12")),
        ("BDAY:--0412", Some("--04-12")),
        ("BDAY:--04-12", Some("--04-12")),
        ("BDAY;X-APPLE-OMIT-YEAR=1604:1604-04-12", Some("--04-12")),
        ("BDAY:1985-04-12T00:00:00Z", Some("1985-04-12")),
        ("BDAY;VALUE=text:circa 1800", None),
        ("BDAY:garbage", None),
    ] {
        let card = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:X\r\n{raw}\r\nEND:VCARD\r\n");
        assert_eq!(parse(&card).unwrap().birthday.as_deref(), want, "{raw}");
    }
    // Writing a year-less birthday on a 3.0 card uses Apple's form; 4.0 uses --MMDD.
    let mut c = parse(NEXTCLOUD).unwrap();
    c.birthday = Some("--12-25".into());
    let out = apply(Some(NEXTCLOUD), &c).unwrap();
    assert!(out.contains("BDAY;VALUE=DATE;X-APPLE-OMIT-YEAR=1604:1604-12-25"), "{out}");
    assert_eq!(parse(&out).unwrap().birthday.as_deref(), Some("--12-25"));
    let mut t = parse(THUNDERBIRD).unwrap();
    t.birthday = Some("1990-01-02".into());
    let out = apply(Some(THUNDERBIRD), &t).unwrap();
    assert!(out.contains("BDAY;VALUE=DATE:19900102"));
    t.birthday = None;
    let out = apply(Some(THUNDERBIRD), &t).unwrap();
    assert!(!out.contains("BDAY"));
}

#[test]
fn dav_vcard_escapes() {
    let mut c = parse(NEXTCLOUD).unwrap();
    c.family_name = "Smith; Jones".into();
    c.notes = "a,b;c\\d\nline two".into();
    c.groups = vec!["Work, UK".into(), "Family".into()];
    let out = apply(Some(NEXTCLOUD), &c).unwrap();
    assert!(out.contains("N:Smith\\; Jones;Sam;Jane;Dr.;PhD\r\n"), "{out}");
    assert!(out.contains("NOTE:a\\,b\\;c\\\\d\\nline two\r\n"));
    assert!(out.contains("CATEGORIES:Work\\, UK,Family\r\n"));
    let back = parse(&out).unwrap();
    assert_eq!(back.family_name, "Smith; Jones");
    assert_eq!(back.notes, "a,b;c\\d\nline two");
    assert_eq!(back.groups, vec!["Work, UK".to_string(), "Family".to_string()]);
}

#[test]
fn dav_vcard_edit_quoted_printable_note_writes_plain() {
    let mut c = parse(OUTLOOK).unwrap();
    c.notes = "Replaced".into();
    let out = apply(Some(OUTLOOK), &c).unwrap();
    assert!(out.contains("NOTE:Replaced\r\n"), "{out}");
    assert!(out.contains("LABEL;WORK;PREF;ENCODING=QUOTED-PRINTABLE:1 Deansgate=0D=0AManchester M3 1AZ"));
    assert!(out.contains("X-MS-OL-DESIGN"));
}

#[test]
fn dav_vcard_new_card() {
    let c = Contact {
        display_name: "Ada Lovelace".into(),
        given_name: "Ada".into(),
        family_name: "Lovelace".into(),
        emails: vec![lv("home", "ada@example.org"), lv("Analytical", "ada@engine.example")],
        phones: vec![lv("cell", "+44 7700 900000")],
        addresses: vec![PostalAddress { label: "home".into(), street: "1 St James's Square".into(), locality: "London".into(), postcode: "SW1Y 4JU".into(), country: "UK".into(), ..Default::default() }],
        birthday: Some("1815-12-10".into()),
        groups: vec!["Mathematicians".into()],
        ..Default::default()
    };
    let out = apply(None, &c).unwrap();
    assert!(out.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Otherworld Dev//OtherLook//EN\r\nUID:"), "{out}");
    assert!(out.ends_with("END:VCARD\r\n"));
    assert!(out.contains("\r\nREV:"));
    assert!(out.contains("\r\nFN:Ada Lovelace\r\n"));
    assert!(out.contains("\r\nN:Lovelace;Ada;;;\r\n"));
    let back = parse(&out).unwrap();
    assert_eq!(back.uid.len(), 36);
    assert_eq!(back.emails, c.emails);
    assert_eq!(back.phones, c.phones);
    assert_eq!(back.addresses, c.addresses);
    assert_eq!(back.birthday, c.birthday);
    assert_eq!(back.groups, c.groups);
    // A given UID is kept.
    let mut c2 = c.clone();
    c2.uid = "fixed-uid".into();
    assert_eq!(parse(&apply(None, &c2).unwrap()).unwrap().uid, "fixed-uid");
    // A lone email still gives a card with an FN.
    let bare = Contact { emails: vec![lv("work", "x@y.example")], ..Default::default() };
    let out = apply(None, &bare).unwrap();
    assert!(out.contains("FN:x@y.example\r\n"));
}

#[test]
fn dav_vcard_search_and_sort() {
    let c = parse(NEXTCLOUD).unwrap();
    let s = search_text(&c);
    assert!(s.contains("sam o'example"));
    assert!(s.contains("sam@example.org"));
    assert!(s.contains("447700900123"));
    assert!(s.contains("example org ltd"));
    assert_eq!(sort_key(&c), "o'example sam");
    let org_only = Contact { display_name: "Acme".into(), ..Default::default() };
    assert_eq!(sort_key(&org_only), "acme");
}

#[test]
fn dav_vcard_rejects_non_vcard() {
    assert!(parse("hello").is_err());
    assert!(apply(Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n"), &Contact::default()).is_err());
}

#[test]
fn dav_vcard_deep_nesting_is_an_error() {
    let text = "BEGIN:VCARD\r\n".repeat(10_000);
    assert!(parse(&text).is_err());
    assert!(apply(Some(&text), &Contact::default()).is_err());
}

#[test]
fn dav_vcard_non_ascii_values_dont_panic() {
    for bday in ["BDAY:1985é412", "BDAY:éééé", "BDAY:--é412", "BDAY:12345678é", "BDAY:日本語です", "BDAY:--0é12", "BDAY:é", "BDAY:1é-04-12"] {
        let card = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:X\r\n{bday}\r\nPHOTO:déta:x\r\nEND:VCARD\r\n");
        let c = parse(&card).unwrap();
        assert_eq!(c.birthday, None, "{bday}");
        assert_eq!(c.photo, None);
        let mut c2 = c.clone();
        for b in ["19é5-04-12", "--é4-12", "日本語です", "--日本", "1985-04-1é"] {
            c2.birthday = Some(b.into());
            let _ = apply(Some(&card), &c2).unwrap();
            let _ = apply(None, &c2).unwrap();
        }
    }
    for photo in ["PHOTO:é", "PHOTO:dataé", "PHOTO:日本", "PHOTO;ENCODING=b;TYPE=日本:abc", "PHOTO:", "PHOTO:daté"] {
        let card = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:X\r\n{photo}\r\nEND:VCARD\r\n");
        let c = parse(&card).unwrap();
        let mut c2 = c.clone();
        c2.photo = Some("data:日本".into());
        let _ = apply(Some(&card), &c2).unwrap();
        c2.photo = Some("é".into());
        let _ = apply(Some(&card), &c2).unwrap();
    }
}

/// Random text mixing format syntax, multi-byte UTF-8 and arbitrary bytes (lossily
/// decoded), so slicing at a non-character boundary would be caught.
pub(crate) fn random_text(rng: &mut impl FnMut() -> u64, syntax: &[&str]) -> String {
    const CHARS: &[&str] = &[
        "é", "日", "本", "😀", "ß", "\u{0}", "Ω", "\r\n", "\n", " ", "\t", ":", ";", "=", ",", "\\", "\"", "-", "T", "Z", "0", "1", "9",
    ];
    let len = (rng() % 60) as usize;
    let mut out = String::new();
    for _ in 0..len {
        match rng() % 5 {
            0 | 1 => out.push_str(syntax[(rng() as usize) % syntax.len()]),
            2 | 3 => out.push_str(CHARS[(rng() as usize) % CHARS.len()]),
            _ => {
                let bytes: Vec<u8> = (0..(rng() % 4)).map(|_| (rng() % 256) as u8).collect();
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    out
}

#[test]
fn dav_vcard_no_panics_on_random_input() {
    let mut rng = crate::dav::recur::tests_rng(0x5eed_1234);
    const SYNTAX: &[&str] = &[
        "BEGIN:VCARD", "END:VCARD", "\r\n", "\r\n ", "item1.", "EMAIL", "TEL", "ADR", "N", "FN", "PHOTO", "BDAY",
        "CATEGORIES", "X-ABLabel", ";TYPE=", "HOME", "CELL", ";ENCODING=b", ";ENCODING=QUOTED-PRINTABLE", "=0", "=C3=A9",
        ":", ";", ",", "\\,", "\\n", "--0229", "19850412", "data:image/png;base64,", "VERSION:4.0", "VERSION:3.0",
        ";X-APPLE-OMIT-YEAR=1604", "\"", "tel:", "mailto:", "1985-é4-12", "dataé",
    ];
    for _ in 0..5000 {
        let text = format!("BEGIN:VCARD\r\n{}", random_text(&mut rng, SYNTAX));
        if let Ok(c) = parse(&text) {
            let _ = search_text(&c);
            let _ = sort_key(&c);
            let mut c2 = c.clone();
            c2.emails.push(lv("Custom", "a@b"));
            c2.notes.push('x');
            c2.birthday = Some("--02-29".into());
            if let Ok(out) = apply(Some(&text), &c2) {
                let _ = parse(&out);
            }
            let _ = apply(Some(&text), &c);
        }
    }
}
