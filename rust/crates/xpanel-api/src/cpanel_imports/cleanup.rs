//! An operator selects rows of one revision. Only the server supplies file names, DNS zone
//! names and indices, and only marked records are left out of the newly built zones.

use super::invalid;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use xpanel_core::Result;

fn bad() -> xpanel_core::XpanelError {
    invalid("invalid cleanup selection")
}

pub(super) fn select(plan: &mut Value, body: &Value) -> Result<()> {
    let count = plan["cleanup"].as_array().map_or(0, Vec::len);
    let Some(input) = body.get("cleanup") else {
        return if count == 0 { Ok(()) } else { Err(bad()) };
    };
    // `"all"` takes every row of the revision the caller names.
    if input == "all" {
        for row in plan["cleanup"].as_array_mut().into_iter().flatten() {
            row["selected"] = json!(true);
        }
        return Ok(());
    }
    let indices = input
        .as_array()
        .filter(|a| a.len() <= count)
        .ok_or_else(bad)?;
    let mut selected = BTreeSet::new();
    for index in indices {
        let n = index
            .as_u64()
            .filter(|n| *n < count as u64)
            .ok_or_else(bad)?;
        if !selected.insert(n as usize) {
            return Err(bad());
        }
    }
    for (i, row) in plan["cleanup"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .enumerate()
    {
        row["selected"] = json!(selected.contains(&i));
    }
    Ok(())
}

pub(super) fn skipped_records(plan: &Value) -> Result<BTreeSet<(&str, usize)>> {
    let mut skip = BTreeSet::new();
    for row in plan["cleanup"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["selected"] == true && r["kind"] == "dns-record")
    {
        for key in row["records"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(bad)?
        {
            let zone = key["zone"].as_str().ok_or_else(bad)?;
            let index = key["index"].as_u64().ok_or_else(bad)? as usize;
            if !plan["dnsZones"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|z| z["zone"] == zone && z["records"].get(index).is_some())
            {
                return Err(bad());
            }
            skip.insert((zone, index));
        }
    }
    Ok(skip)
}

pub(super) fn restore(plan: &Value, mut request: Value, delta: bool) -> Value {
    let selection: Vec<_> = plan["cleanup"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["selected"] == true && (!delta || r["kind"] != "dns-record"))
        .map(|r| json!({"kind":r["kind"],"target":r["target"]}))
        .collect();
    if !selection.is_empty() {
        request["cleanup"] = json!(selection);
        if delta {
            request["delta"] = json!(true);
        }
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reviewed_indices_choose_which_records_to_omit_and_files_to_move() {
        let mut plan = json!({"cleanup":[
            {"kind":"file","target":".cpanel","selected":true},
            {"kind":"dns-record","target":"webmail.bob.example A","records":[{"zone":"bob.example","index":1}],"selected":true},
            {"kind":"file","target":"public_html/php.ini","selected":true}],
            "dnsZones":[{"zone":"bob.example","records":[{"name":"@"},{"name":"webmail"}]}]});
        for body in [
            json!({}),
            json!({"cleanup":["../bad"]}),
            json!({"cleanup":[0,0]}),
            json!({"cleanup":[3]}),
            json!({"cleanup":[-1]}),
        ] {
            assert!(select(&mut plan, &body).is_err());
        }
        plan["cleanup"][0]["selected"] = json!(false);
        select(&mut plan, &json!({"cleanup":"all"})).unwrap();
        let rows = plan["cleanup"].as_array().unwrap();
        assert!(rows.iter().all(|row| row["selected"] == true));
        select(&mut plan, &json!({"cleanup":[1,2]})).unwrap();
        assert_eq!(
            skipped_records(&plan).unwrap(),
            BTreeSet::from([("bob.example", 1)])
        );
        assert_eq!(
            restore(&plan, json!({}), false)["cleanup"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            restore(&plan, json!({}), true),
            json!({"cleanup":[{"kind":"file","target":"public_html/php.ini"}],"delta":true})
        );
        select(&mut plan, &json!({"cleanup":[]})).unwrap();
        assert!(skipped_records(&plan).unwrap().is_empty());
        assert_eq!(restore(&plan, json!({}), false), json!({}));
    }
}
