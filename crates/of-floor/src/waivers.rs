//! Base-ref waiver loading, scope matching, and malformed/refused waiver diagnostics,
//! mirroring `runtime/scripts/floor_guard.py:1009-1214`.

use crate::Finding;
use of_common::decisions::{self, DecisionRecord};

const WAIVER_ID_PREFIX: &str = "floor-waiver:";

pub fn path_waived_by(token: &str, path: &str) -> bool {
    if token == path {
        return true;
    }
    let Some(base) = token.strip_suffix("/**") else {
        return false;
    };
    let prefix: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    if prefix.is_empty() {
        return false;
    }
    let path_parts: Vec<&str> = path.split('/').collect();
    path_parts.len() >= prefix.len() && path_parts[..prefix.len()] == prefix[..]
}

fn waiver_records(
    waiver_lines: &[String],
    grant_pub: Option<&[u8; 32]>,
    verified_only: bool,
) -> Vec<DecisionRecord> {
    let mut records = Vec::new();
    for line in waiver_lines {
        if let Some(rec) = decisions::parse_line(line) {
            if rec.id.trim().starts_with(WAIVER_ID_PREFIX) {
                records.push(rec);
            }
        }
    }
    // A waiver id with any record whose stamp cannot be read grants nothing: dropping only that
    // record could drop the retirement and leave the grant standing (#811 AR-09, fail closed).
    let unreadable: std::collections::HashSet<String> = records
        .iter()
        // The same for a record holding a line-break character, which standing() drops as
        // malformed (#811 AR-37): a `superseded` written with one must still retire.
        .filter(|r| decisions::instant(&r.ts).is_none() || decisions::has_line_break(&r.raw))
        .map(|r| r.id.trim().to_string())
        .collect();
    records.retain(|r| !unreadable.contains(r.id.trim()));
    let filtered = if verified_only {
        let stood = decisions::standing(&records, grant_pub);
        // The newest one-way line on a waiver id must itself stand, or the id grants nothing:
        // standing() drops a one-way line whose signature nothing verifies (no key pinned, or
        // the pinned key does not verify it), and dropping only that line dropped the
        // retirement and left the older grant standing (#811 AR-114; fail closed, as AR-09 did for
        // an unreadable stamp).
        let mut newest: std::collections::HashMap<&str, (_, &DecisionRecord)> =
            std::collections::HashMap::new();
        for (position, record) in records.iter().enumerate() {
            if record.class != "one-way" {
                continue;
            }
            let key = decisions::recency(record, position);
            match newest.get(record.id.as_str()) {
                Some((current, _)) if *current >= key => {}
                _ => {
                    newest.insert(record.id.as_str(), (key, record));
                }
            }
        }
        // standing() keeps or drops a one-way line on its own text alone, so the raw line
        // identifies it (two identical lines stand or fall together).
        let blocked: std::collections::HashSet<&str> = newest
            .iter()
            .filter(|(_, (_, record))| !stood.iter().any(|kept| kept.raw == record.raw))
            .map(|(ident, _)| *ident)
            .collect();
        stood
            .into_iter()
            .filter(|r| !blocked.contains(r.id.as_str()))
            .collect()
    } else {
        records
    };
    decisions::active(&filtered)
}

fn scoped_allows<'a>(finding: &Finding, records: &'a [DecisionRecord]) -> Vec<&'a DecisionRecord> {
    let mut out = Vec::new();
    for rec in records {
        // The answer field as written, padded only by space or tab, as the reference engine
        // compares it (#811 AR-37): `trim()` also took Unicode spaces, so `allow\u{a0}` granted.
        let answer = rec
            .raw
            .split(decisions::SEP_CHAR)
            .nth(3)
            .unwrap_or("")
            .trim_matches(|c| c == ' ' || c == '\t');
        if !answer.eq_ignore_ascii_case("allow") {
            continue;
        }
        let rest = &rec.id.trim()[WAIVER_ID_PREFIX.len()..];
        let Some((rule, scope)) = rest.split_once(':') else {
            continue;
        };
        if rule == finding.rule && path_waived_by(scope, &finding.path) {
            out.push(rec);
        }
    }
    out
}

pub fn is_waived(finding: &Finding, waiver_lines: &[String], grant_pub: Option<&[u8; 32]>) -> bool {
    if finding.path.is_empty() {
        return false;
    }
    let active = waiver_records(waiver_lines, grant_pub, true);
    for rec in scoped_allows(finding, &active) {
        if decisions::grant_problems(rec, grant_pub).is_empty() {
            return true;
        }
    }
    false
}

pub fn refused_waivers(
    finding: &Finding,
    waiver_lines: &[String],
    grant_pub: Option<&[u8; 32]>,
) -> Vec<(String, String)> {
    if finding.path.is_empty() {
        return Vec::new();
    }
    let newest = waiver_records(waiver_lines, grant_pub, false);
    let mut out = Vec::new();
    for rec in scoped_allows(finding, &newest) {
        let problems = decisions::grant_problems(rec, grant_pub);
        if !problems.is_empty() {
            out.push((rec.raw.clone(), problems.join("; ")));
        }
    }
    out
}

pub fn malformed_waivers(waiver_lines: &[String]) -> Vec<(String, String)> {
    let mut notes = Vec::new();
    for line in waiver_lines {
        let Some(rec) = decisions::parse_line(line) else {
            continue;
        };
        let ident = rec.id.trim();
        if ident == "floor-waiver" {
            notes.push((
                rec.raw,
                "its scope is not in the id — waivers carry it there now, so the ledger can retire one without retiring all of them".to_string(),
            ));
        } else if let Some(rest) = ident.strip_prefix(WAIVER_ID_PREFIX) {
            let valid = match rest.split_once(':') {
                Some((rule, scope)) => !rule.is_empty() && !scope.is_empty(),
                None => false,
            };
            if !valid {
                notes.push((
                    rec.raw,
                    "its id is not `floor-waiver:<rule>:<path-or-glob>`".to_string(),
                ));
            }
        }
    }
    notes
}
