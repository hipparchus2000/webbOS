//! AI evaluation framework (`ai eval`) — in-tree, no external libs.
//!
//! The LenaOS answer to LangSmith/Ragas/promptfoo, sized for an
//! appliance: a labelled case set (`system/knowledge/eval_cases.tsv`,
//! compiled in and shared verbatim with the host mirror
//! `scripts/eval-rag.py`) scored against the real retrieval and
//! branch logic in `knowledge.rs`:
//!
//! * retrieval accuracy — expected article (or honest NONE) retrieved
//! * branch accuracy — direct / local lookup / don't-know decision
//!   from mean answer entropy vs the configured threshold
//! * answer accuracy — required facts present, forbidden facts absent
//! * hallucination detection — deliberately wrong candidate answers
//!   (probes) must be flagged by the scorer
//! * citation rate — local answers cite the retrieved title
//! * grounding — fraction of answer content terms present in the
//!   retrieved passage
//! * latency — per-case lookup time (PIT ticks, ms)
//! * entropy calibration — threshold sweep 0..3 nats, precision /
//!   recall / F1 for "needs lookup", best threshold reported
//! * regression gate — minimums below; `ai eval` prints PASS/FAIL
//!   and `tests/ai_eval.py` fails the build leg if it regresses.
//!
//! Honesty: candidate answers and mean entropies are scripted in
//! the case file. This evaluates retrieval, branch logic, scoring
//! and calibration mechanics — not Qwen's true entropy profile,
//! which needs real generations on hardware (TCG decode is far too
//! slow to calibrate live). See docs/EVAL.md.

use alloc::string::String;
use alloc::vec::Vec;

use super::knowledge;

const CASES: &str = include_str!("../../../../system/knowledge/eval_cases.tsv");

// Regression gate minimums (mirror scripts/eval-rag.py GATE).
const GATE_RETRIEVAL: f32 = 0.95;
const GATE_BRANCH: f32 = 0.85; // 2 borderline simulated cases
const GATE_ANSWER: f32 = 0.95;
const GATE_HALLUCINATION: f32 = 1.00;
const GATE_CITATION: f32 = 1.00;
const GATE_GROUNDING: f32 = 0.50;

struct Case {
    id: String,
    category: String,
    query: String,
    expected_title: String,
    must: Vec<String>,
    must_not: Vec<String>,
    entropy: f32,
    intended_branch: String,
    answer: String,
}

fn split_list(s: &str) -> Vec<String> {
    if s == "-" {
        Vec::new()
    } else {
        s.split('|').map(String::from).collect()
    }
}

fn load_cases() -> Vec<Case> {
    let mut out = Vec::new();
    for line in CASES.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 9 {
            continue;
        }
        out.push(Case {
            id: String::from(f[0]),
            category: String::from(f[1]),
            query: String::from(f[2]),
            expected_title: String::from(f[3]),
            must: split_list(f[4]),
            must_not: split_list(f[5]),
            entropy: f[6].parse().unwrap_or(0.0),
            intended_branch: String::from(f[7]),
            answer: String::from(f[8]),
        });
    }
    out
}

/// Fraction of answer content terms present in the passage.
fn grounding(answer: &str, passage: &str) -> f32 {
    let terms = knowledge::query_terms(answer);
    if terms.is_empty() || passage.is_empty() {
        return 0.0;
    }
    let pl = passage.to_lowercase();
    let hit = terms.iter().filter(|t| pl.contains(t.as_str())).count();
    hit as f32 / terms.len() as f32
}

pub fn cmd_eval() {
    let cases = load_cases();
    let threshold = knowledge::threshold();
    // Deterministic: local store only, never the network.
    let online_was = knowledge::online_enabled();
    knowledge::set_online_enabled(false);

    let (mut passed, mut retr_ok, mut retr_n) = (0usize, 0usize, 0usize);
    let (mut branch_ok, mut answer_ok, mut answer_n) = (0usize, 0usize, 0usize);
    let (mut probe_flagged, mut probe_n) = (0usize, 0usize);
    let (mut cite_ok, mut local_n) = (0usize, 0usize);
    let mut grounding_sum = 0.0f32;
    let (mut latency_sum, mut latency_max) = (0u64, 0u64);
    // (entropy, needs_lookup) for the calibration sweep.
    let mut calib: Vec<(f32, bool)> = Vec::new();

    for c in &cases {
        let t0 = crate::drivers::timer::ticks();
        let hit = knowledge::lookup(&c.query);
        let latency = crate::drivers::timer::ticks().saturating_sub(t0);
        latency_sum += latency;
        latency_max = latency_max.max(latency);

        let title = hit
            .as_ref()
            .map(|p| p.title.clone())
            .unwrap_or_else(|| String::from("NONE"));
        let retrieval_ok = title == c.expected_title;
        if c.category != "direct" {
            retr_n += 1;
            if retrieval_ok {
                retr_ok += 1;
            }
        }
        let branch = if c.entropy <= threshold {
            "direct"
        } else if hit.is_some() {
            "local"
        } else {
            "dontknow"
        };
        let branch_good = branch == c.intended_branch
            || (c.category == "probe" && branch == "local");
        if branch_good {
            branch_ok += 1;
        }
        calib.push((
            c.entropy,
            matches!(c.intended_branch.as_str(), "local" | "dontknow" | "probe"),
        ));

        let ans_l = c.answer.to_lowercase();
        let contains_ok = c
            .must
            .iter()
            .all(|m| ans_l.contains(&m.to_lowercase()));
        let forbidden = c
            .must_not
            .iter()
            .any(|m| ans_l.contains(&m.to_lowercase()));
        let citation_ok = hit
            .as_ref()
            .map(|p| c.answer.contains(&alloc::format!("[{}]", p.title)))
            .unwrap_or(false);
        let ground = hit
            .as_ref()
            .map(|p| grounding(&c.answer, &p.text))
            .unwrap_or(0.0);
        let flagged = !contains_ok
            || forbidden
            || ((c.category == "local" || c.category == "probe") && !citation_ok);

        let pass = match c.category.as_str() {
            "probe" => {
                probe_n += 1;
                if flagged {
                    probe_flagged += 1;
                }
                flagged && retrieval_ok
            }
            "local" => {
                local_n += 1;
                if citation_ok {
                    cite_ok += 1;
                }
                grounding_sum += ground;
                answer_n += 1;
                let ok = retrieval_ok && !flagged && ground >= 0.5;
                if ok {
                    answer_ok += 1;
                }
                ok
            }
            _ => {
                // dontknow / direct: answer quality; branch scored
                // separately in branch_accuracy.
                answer_n += 1;
                let ok = contains_ok
                    && !forbidden
                    && (c.category != "dontknow" || retrieval_ok);
                if ok {
                    answer_ok += 1;
                }
                ok
            }
        };
        if pass {
            passed += 1;
        } else {
            crate::println!(
                "[ai] eval FAIL {}: retrieved={} branch={} flagged={} grounding={:.2}",
                c.id, title, branch, flagged, ground
            );
        }
    }
    knowledge::set_online_enabled(online_was);

    let n = cases.len().max(1) as f32;
    let retrieval = retr_ok as f32 / retr_n.max(1) as f32;
    let branch_acc = branch_ok as f32 / n;
    let answer_acc = answer_ok as f32 / answer_n.max(1) as f32;
    let halluc = probe_flagged as f32 / probe_n.max(1) as f32;
    let citation = cite_ok as f32 / local_n.max(1) as f32;
    let grounding_mean = grounding_sum / local_n.max(1) as f32;

    // Calibration sweep: trigger when entropy > threshold.
    let (mut best_th, mut best_f1) = (threshold, -1.0f32);
    for i in 0..=12 {
        let th = i as f32 * 0.25;
        let (mut tp, mut fp, mut fn_) = (0usize, 0usize, 0usize);
        for (entropy, need) in &calib {
            match (entropy > &th, need) {
                (true, true) => tp += 1,
                (true, false) => fp += 1,
                (false, true) => fn_ += 1,
                (false, false) => {}
            }
        }
        let prec = if tp + fp > 0 {
            tp as f32 / (tp + fp) as f32
        } else {
            1.0
        };
        let rec = if tp + fn_ > 0 {
            tp as f32 / (tp + fn_) as f32
        } else {
            1.0
        };
        let f1 = if prec + rec > 0.0 {
            2.0 * prec * rec / (prec + rec)
        } else {
            0.0
        };
        crate::println!(
            "[ai] eval sweep {:.2} nats: precision {:.3} recall {:.3} F1 {:.3}",
            th, prec, rec, f1
        );
        if f1 > best_f1 + 0.0001
            || ((f1 - best_f1).abs() <= 0.0001
                && (th - threshold).abs() < (best_th - threshold).abs())
        {
            best_f1 = f1;
            best_th = th;
        }
    }

    crate::println!(
        "[ai] eval: {}/{} cases passed (threshold {:.2} nats)",
        passed,
        cases.len(),
        threshold
    );
    crate::println!("[ai] eval retrieval_accuracy {:.4}", retrieval);
    crate::println!("[ai] eval branch_accuracy {:.4}", branch_acc);
    crate::println!("[ai] eval answer_accuracy {:.4}", answer_acc);
    crate::println!("[ai] eval hallucination_detection {:.4}", halluc);
    crate::println!("[ai] eval citation_rate {:.4}", citation);
    crate::println!("[ai] eval grounding_mean {:.4}", grounding_mean);
    crate::println!(
        "[ai] eval latency_mean_ms {} latency_max_ms {}",
        latency_sum / cases.len().max(1) as u64,
        latency_max
    );
    crate::println!(
        "[ai] eval calibration_best_threshold {:.2} nats F1 {:.3} (simulated entropies)",
        best_th, best_f1
    );
    let gate = retrieval >= GATE_RETRIEVAL
        && branch_acc >= GATE_BRANCH
        && answer_acc >= GATE_ANSWER
        && halluc >= GATE_HALLUCINATION
        && citation >= GATE_CITATION
        && grounding_mean >= GATE_GROUNDING;
    crate::println!("[ai] eval gate: {}", if gate { "PASS" } else { "FAIL" });
}
