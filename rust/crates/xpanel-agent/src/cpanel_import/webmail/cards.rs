//! vCards for the contacts of webmails that keep none: Horde has a column for each part of a contact, and SnappyMail
//! and RainLoop have numbered properties, one of which holds SnappyMail's whole contact as a jCard (RFC 7095).

use serde_json::Value;

use crate::mail_calendar::encode_text;

/// A part of a contact as its webmail keeps it: the column or the number of the property, its types and its value.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Field {
    pub(super) name: String,
    pub(super) kinds: String,
    pub(super) value: String,
}

/// The columns of Horde's address book that are one line of a vCard each, as Horde itself writes them.
const HORDE: &[(&str, &str)] = &[
    ("alias", "NICKNAME"),
    ("nickname", "NICKNAME"),
    ("email", "EMAIL;TYPE=INTERNET"),
    ("homeemail", "EMAIL;TYPE=HOME"),
    ("workemail", "EMAIL;TYPE=WORK"),
    ("cellphone", "TEL;TYPE=CELL"),
    ("homephone", "TEL;TYPE=HOME"),
    ("homephone2", "TEL;TYPE=HOME"),
    ("workphone", "TEL;TYPE=WORK"),
    ("workphone2", "TEL;TYPE=WORK"),
    ("companyphone", "TEL;TYPE=WORK"),
    ("assistantphone", "TEL;TYPE=X-ASSISTANT"),
    ("carphone", "TEL;TYPE=CAR"),
    ("radiophone", "TEL;TYPE=VOICE"),
    ("fax", "TEL;TYPE=FAX"),
    ("homefax", "TEL;TYPE=FAX,HOME"),
    ("pager", "TEL;TYPE=PAGER"),
    ("title", "TITLE"),
    ("role", "ROLE"),
    ("url", "URL"),
    ("bday", "BDAY"),
    ("anniversary", "X-ANNIVERSARY"),
    ("spouse", "X-SPOUSE"),
    ("manager", "X-MANAGER"),
    ("assistant", "X-ASSISTANT"),
    ("imaddress", "IMPP"),
    ("imaddress2", "IMPP"),
    ("imaddress3", "IMPP"),
    ("tz", "TZ"),
    ("freebusyurl", "FBURL"),
    ("notes", "NOTE"),
];
/// Its columns of a postal address, in the order of a vCard's `ADR`; None is a part that Horde has not.
const ADDRESS: [Option<&str>; 7] = [
    Some("pob"),
    None,
    Some("street"),
    Some("city"),
    Some("province"),
    Some("postalcode"),
    Some("country"),
];
/// The numbered properties of SnappyMail and RainLoop that are one line of a vCard each, and the one of the jCard.
const NUMBERED: &[(&str, &str)] = &[
    ("18", "NICKNAME"),
    ("30", "EMAIL"),
    ("31", "TEL"),
    ("32", "URL"),
    ("40", "BDAY"),
    ("110", "NOTE"),
];
const JCARD: &str = "251";

/// The vCard of a contact in the webmail `store`.
pub(super) fn vcard(store: &str, fields: &[Field]) -> String {
    let of = |name: &str| {
        let own = fields.iter().find(|f| f.name == name);
        own.map(|f| f.value.trim()).unwrap_or_default()
    };
    let horde = store == "horde";
    if !horde && let Some(card) = from_jcard(of(JCARD)) {
        return card;
    }
    let names = if horde {
        [
            "lastname",
            "firstname",
            "middlenames",
            "nameprefix",
            "namesuffix",
        ]
        .map(of)
    } else {
        ["16", "15", "17", "20", "21"].map(of)
    };
    let [last, first, middle, prefix, suffix] = names;
    let mut full = of(if horde { "" } else { "10" }).to_owned();
    if full.is_empty() {
        let words = [prefix, first, middle, last, suffix].into_iter();
        full = words
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }
    if full.is_empty() && horde {
        let other = [of("alias"), of("company")];
        full = other
            .iter()
            .find(|w| !w.is_empty())
            .copied()
            .unwrap_or_default()
            .to_owned();
    }
    let mut lines = Vec::new();
    let mut add = |name: &str, parts: &[&str]| {
        if parts.iter().any(|p| !p.is_empty()) {
            let address = matches!(name, "URL" | "FBURL" | "IMPP");
            let written = |p: &&str| if address { on_a_line(p) } else { text(p) };
            let parts: Vec<String> = parts.iter().map(written).collect();
            lines.push(format!("{name}:{}", parts.join(";")));
        }
    };
    add("FN", &[&full]);
    add("N", &names);
    for (name, line) in if horde { HORDE } else { NUMBERED } {
        for field in fields.iter().filter(|f| f.name == *name) {
            let value = field.value.trim();
            let value = if line.starts_with("EMAIL") {
                bare(value)
            } else {
                value
            };
            add(&format!("{line}{}", types(&field.kinds)), &[value]);
        }
    }
    if horde {
        add("ORG", &[of("company"), of("department")]);
        for (place, kind) in [
            ("home", ";TYPE=HOME"),
            ("work", ";TYPE=WORK"),
            ("other", ""),
        ] {
            let parts = ADDRESS.map(|part| part.map_or("", |part| of(&format!("{place}{part}"))));
            add(&format!("ADR{kind}"), &parts);
        }
    }
    whole(lines)
}

/// `value` as a text of a vCard, where a line break is two letters.
fn text(value: &str) -> String {
    let value = value.replace("\r\n", "\n").replace('\r', "\n");
    encode_text(&value.replace(|c: char| c.is_control() && !matches!(c, '\n' | '\t'), ""))
}

/// `value` as an address or a date of a vCard, which has no escapes.
fn on_a_line(value: &str) -> String {
    value.replace(|c: char| c.is_control(), "")
}

fn whole(lines: Vec<String>) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\n{}\r\nEND:VCARD\r\n",
        lines.join("\r\n")
    )
}

/// The address in `Name <address>`.
fn bare(email: &str) -> &str {
    let inner = email.rsplit_once('<').and_then(|(_, a)| a.split_once('>'));
    inner.map_or(email, |(address, _)| address.trim())
}

/// The types of a property, `Mobile,Home`, as a parameter.
fn types(kinds: &str) -> String {
    let kinds = kinds.split(',').map(|k| k.trim().to_ascii_uppercase());
    let kinds: Vec<String> = kinds
        .filter(|k| is_word(k))
        .map(|k| if k == "MOBILE" { "CELL".to_owned() } else { k })
        .collect();
    if kinds.is_empty() {
        String::new()
    } else {
        format!(";TYPE={}", kinds.join(","))
    }
}

fn is_word(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The vCard of `jcard`: `["vcard", [["fn", {}, "text", "Laila"], ...]]`. None where it is none.
fn from_jcard(jcard: &str) -> Option<String> {
    let card: Value = serde_json::from_str(jcard).ok()?;
    if card[0] != "vcard" {
        return None;
    }
    let mut lines = Vec::new();
    for property in card[1].as_array()? {
        let [
            Value::String(name),
            params,
            Value::String(kind),
            values @ ..,
        ] = property.as_array()?.as_slice()
        else {
            return None;
        };
        let name = name.to_ascii_uppercase();
        if !is_word(&name) || matches!(name.as_str(), "VERSION" | "BEGIN" | "END") {
            continue;
        }
        let is_text = matches!(kind.as_str(), "text" | "unknown");
        let mut line = String::new();
        let mut more = String::new();
        for (key, value) in params.as_object().into_iter().flatten() {
            let all = match value {
                Value::Array(all) => all.iter().filter_map(plain).collect(),
                one => plain(one).into_iter().collect::<Vec<_>>(),
            };
            let all: Vec<String> = (all.iter())
                .map(|v| on_a_line(v).replace('"', ""))
                .map(|v| {
                    if v.contains([':', ';', ',']) {
                        format!("\"{v}\"")
                    } else {
                        v
                    }
                })
                .collect();
            if key == "group" && all.len() == 1 && is_word(&all[0]) {
                line = format!("{}.", all[0]);
            } else if is_word(key) && !all.is_empty() {
                more += &format!(";{}={}", key.to_ascii_uppercase(), all.join(","));
            }
        }
        // A number is a text in the vCards of this panel.
        let number = (name == "TEL" && kind == "uri").then_some("tel:");
        if !is_text && number.is_none() && is_word(kind) {
            more += &format!(";VALUE={kind}");
        }
        let written = |value: &Value| {
            let word = plain(value).unwrap_or_default();
            let word = number.and_then(|n| word.strip_prefix(n)).unwrap_or(&word);
            if is_text || number.is_some() {
                text(word)
            } else {
                on_a_line(word)
            }
        };
        let list = |values: &[Value]| values.iter().map(written).collect::<Vec<_>>().join(",");
        let values: Vec<String> = (values.iter())
            .map(|value| match value {
                Value::Array(parts) => (parts.iter())
                    .map(|part| match part {
                        Value::Array(all) => list(all),
                        one => written(one),
                    })
                    .collect::<Vec<_>>()
                    .join(";"),
                one => written(one),
            })
            .collect();
        let value = values.join(",");
        if !value.trim_matches([';', ',']).is_empty() {
            lines.push(format!("{line}{name}{more}:{value}"));
        }
    }
    (!lines.is_empty()).then(|| whole(lines))
}

/// A value of a jCard as it stands in a vCard.
fn plain(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string().to_uppercase()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jcard_keeps_what_the_contact_had_and_can_add_no_line() {
        let text = |jcard: &str| from_jcard(jcard);
        let whole = text(
            r#"["vcard", [["version", {}, "text", "4.0"],
                ["fn", {}, "text", "A; B\r\nX-EVIL:1"],
                ["email", {"type": ["home", "pref"], "group": "item1", "x-a": "a:b\"c\nd"}, "text", "a@b.example"],
                ["tel", {"type": "cell"}, "uri", "tel:+1-555"],
                ["org", {}, "text", ["One", ["Two", "Three"]]],
                ["categories", {}, "text", "x", "y"],
                ["bday", {}, "date", "1990-02-03"],
                ["url", {}, "uri", "https://a.example/?a,b\r\nX-EVIL:2"],
                ["x\r\nevil", {}, "text", "no"], ["note", {}, "text", ""]]]"#,
        );
        let lines = [
            "BEGIN:VCARD",
            "VERSION:3.0",
            "FN:A\\; B\\nX-EVIL:1",
            "item1.EMAIL;TYPE=home,pref;X-A=\"a:bcd\":a@b.example",
            "TEL;TYPE=cell:+1-555",
            "ORG:One;Two,Three",
            "CATEGORIES:x,y",
            "BDAY;VALUE=date:1990-02-03",
            "URL;VALUE=uri:https://a.example/?a,bX-EVIL:2",
            "END:VCARD",
            "",
        ];
        assert_eq!(whole.unwrap(), lines.join("\r\n"));
        for none in [
            "",
            "{}",
            "[]",
            r#"["vcard"]"#,
            r#"["vcard", [["fn"]]]"#,
            r#"["vcard", []]"#,
        ] {
            assert_eq!(text(none), None, "{none}");
        }
    }

    #[test]
    fn a_contact_of_horde_has_a_line_for_each_part() {
        let field = |(name, value): (&str, &str)| Field {
            name: name.to_owned(),
            kinds: String::new(),
            value: value.to_owned(),
        };
        let fields = [
            ("alias", "Bobby"),
            ("email", "Bob B <bob@one.example>"),
            ("workstreet", "Street 5\nFloor 2"),
            ("workcountry", "PS"),
            ("url", "https://a.example/?a;b"),
            ("yomilastname", "x"),
        ];
        let lines = [
            "BEGIN:VCARD",
            "VERSION:3.0",
            "FN:Bobby",
            "NICKNAME:Bobby",
            "EMAIL;TYPE=INTERNET:bob@one.example",
            "URL:https://a.example/?a;b",
            "ADR;TYPE=WORK:;;Street 5\\nFloor 2;;;;PS",
            "END:VCARD",
            "",
        ];
        assert_eq!(vcard("horde", &fields.map(field)), lines.join("\r\n"));
    }
}
