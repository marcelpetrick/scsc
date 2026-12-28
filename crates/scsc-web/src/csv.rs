// SPDX-License-Identifier: GPL-3.0-or-later
//! Export of checks.

use scsc_core::Measurement;
use serde_json::Value;

use crate::time::iso_utc;

/// These come first; all other fields follow in the order of their names. New fields of a
/// check are exported without a change here.
const FIRST: [&str; 14] = [
    "id",
    "started_at_ms",
    "utc_offset_min",
    "status",
    "download_mbps",
    "upload_mbps",
    "ping_ms",
    "ping_jitter_ms",
    "packet_loss_pct",
    "download_server",
    "upload_server",
    "conn_type",
    "ssid",
    "isp",
];

/// Text as one cell. Spreadsheets run cells that start like a formula, and names of networks
/// come from strangers, so such text gets a leading apostrophe. With other settings than a
/// comma a spreadsheet also starts a cell inside of the text, whatever the quotes say.
pub fn text_cell(text: &str) -> String {
    let mut safe = String::with_capacity(text.len() + 1);
    for (i, part) in text.split_inclusive([';', '\t', '\n', '\r']).enumerate() {
        // Quotes at the start of such an inner cell vanish and would only hide the formula.
        let read = if i == 0 {
            part
        } else {
            part.trim_start_matches('"')
        };
        if read.starts_with(['=', '+', '-', '@', '\t', '\r']) {
            safe.push('\'');
        }
        safe.push_str(part);
    }
    if safe.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

fn cell(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => text_cell(s),
        Some(other) => other.to_string(),
    }
}

/// With a byte order mark, without which some spreadsheets break umlauts.
pub fn export(checks: &[&Measurement]) -> String {
    let rows: Vec<Value> = checks
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect();
    let mut names: Vec<&str> = FIRST.to_vec();
    if let Some(fields) = rows.first().and_then(Value::as_object) {
        let rest = fields
            .keys()
            .map(String::as_str)
            .filter(|k| !FIRST.contains(k));
        names.extend(rest);
    }
    let mut out = format!("\u{feff}started_utc,{}\r\n", names.join(","));
    for (m, row) in checks.iter().zip(&rows) {
        out.push_str(&iso_utc(m.started_at_ms));
        for name in &names {
            out.push(',');
            out.push_str(&cell(row.get(*name)));
        }
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An export of an empty time still opens as a table with the usual columns.
    #[test]
    fn an_export_without_checks_is_only_the_head() {
        assert_eq!(
            export(&[]),
            "\u{feff}started_utc,id,started_at_ms,utc_offset_min,status,download_mbps,upload_mbps,\
             ping_ms,ping_jitter_ms,packet_loss_pct,download_server,upload_server,conn_type,ssid,\
             isp\r\n"
        );
    }
}
