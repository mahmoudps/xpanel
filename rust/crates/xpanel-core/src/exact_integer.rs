//! An optional whole number that may be above 2^53, in JSON. JavaScript rounds such a number, so
//! it is written as text (`"9223372036854775807"`); a plain number is read too, so a request or a
//! saved record may hold a small one either way.

use serde::{Deserialize, Deserializer, Serializer, de};

pub fn serialize<S: Serializer>(value: &Option<u64>, out: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(n) => out.collect_str(n),
        None => out.serialize_none(),
    }
}

pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Number(u64),
        Text(String),
    }
    Option::<Written>::deserialize(input)?
        .map(|written| match written {
            Written::Number(n) => Ok(n),
            Written::Text(text) => text.parse().map_err(de::Error::custom),
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};
    use serde_json::json;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Limits {
        #[serde(with = "super", default, skip_serializing_if = "Option::is_none")]
        files: Option<u64>,
    }

    #[test]
    fn the_largest_value_survives_and_a_plain_number_is_read() {
        let most = Limits {
            files: Some(i64::MAX as u64),
        };
        let written = serde_json::to_value(&most).unwrap();
        assert_eq!(written, json!({ "files": "9223372036854775807" }));
        assert_eq!(serde_json::from_value::<Limits>(written).unwrap(), most);
        let plain: Limits = serde_json::from_value(json!({ "files": 65_536 })).unwrap();
        assert_eq!(plain.files, Some(65_536));
        let none: Limits = serde_json::from_value(json!({})).unwrap();
        assert_eq!(none.files, None);
        assert!(serde_json::from_value::<Limits>(json!({ "files": "many" })).is_err());
    }
}
