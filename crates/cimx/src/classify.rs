//! The paid classifier: for a picture no free step settles (its own top folder tag, a source album, a metadata rule),
//! one closed question to a hosted decision model, answered with a probability for each declared category. A verdict
//! below the declared threshold settles nothing: the picture is never guessed, it stays unsettled and the hunt lists
//! it. Verdicts are kept in the state folder, so a picture is asked once per question.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::declaration::Classifier;

pub const MODEL: &str = "@cf/cloudflare/clef-flash";
/// Units per input token (the provider's price list for the model; its answers cost nothing).
const INPUT_UNITS: f64 = 3455.0 / 1_000_000.0;
/// The question's own overhead in tokens, beyond the text and the picture (measured: about 120 for a short choice).
const QUESTION_TOKENS: f64 = 200.0;

/// The question as sent: the instruction and each category's sentence. Its hash names the question a verdict
/// answered, so a changed declaration asks again.
pub fn question(classifier: &Classifier) -> Value {
    json!({"type": "choice", "instructions": classifier.question, "criteria": classifier.categories})
}

/// The request body: the facts as the state, the picture before them.
pub fn request(classifier: &Classifier, state: &str, picture: Option<&[u8]>) -> Value {
    let mut body = json!({"model": "clef-flash", "state": state, "questions": {"category": question(classifier)}});
    if let Some(bytes) = picture {
        body["images"] = json!([{"content_type": "image/jpeg", "base64": base64::engine::general_purpose::STANDARD.encode(bytes)}]);
    }
    body
}

/// The tokens a picture of this size is billed as: 32 by 32 pixel patches of the picture scaled to between about
/// 65,000 pixels and one megapixel, plus 3 markers, at most 1,024 (the provider's rule).
pub fn picture_tokens(width: u32, height: u32) -> f64 {
    let (mut width, mut height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let area = width * height;
    let scale = if area < 65_536.0 { (65_536.0 / area).sqrt() } else if area > 1_048_576.0 { (1_048_576.0 / area).sqrt() } else { 1.0 };
    width = (width * scale / 32.0).round().max(1.0);
    height = (height * scale / 32.0).round().max(1.0);
    (width * height + 3.0).min(1024.0)
}

/// The worst case of a call, reserved before it is made.
pub fn estimate(classifier: &Classifier, state: &str, picture_tokens: f64) -> f64 {
    let characters = (serde_json::to_string(&question(classifier)).map_or(0, |text| text.len()) + state.len()) as f64;
    (characters / 3.0 + QUESTION_TOKENS + picture_tokens) * INPUT_UNITS
}

/// The classifier's answer for one picture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    /// The most probable category.
    pub category: String,
    pub probability: f64,
    pub probabilities: BTreeMap<String, f64>,
    /// Whether the probability reached the threshold: only then is the category the picture's.
    pub settled: bool,
    /// The hash of the question it answered.
    pub question: String,
    pub neurons: f64,
}

/// The verdict of a provider response, and the units it cost; an answer outside the declared choices is an error.
pub fn check(response: &Value, classifier: &Classifier) -> (Result<Verdict, String>, f64) {
    let result = response.get("result").unwrap_or(response);
    let units = result["usage"]["neurons"].as_f64().unwrap_or_else(|| result["usage"]["input_tokens"].as_f64().unwrap_or(0.0) * INPUT_UNITS);
    let verdict = (|| {
        let answer = &result["answers"]["category"];
        let probabilities: BTreeMap<String, f64> = answer["probabilities"]
            .as_object()
            .ok_or("no probabilities")?
            .iter()
            .filter_map(|(category, value)| value.as_f64().map(|value| (category.clone(), value)))
            .collect();
        if probabilities.keys().any(|category| !classifier.categories.contains_key(category)) || probabilities.is_empty() {
            return Err("an answer outside the declared categories".to_owned());
        }
        let (category, probability) = probabilities
            .iter()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .map(|(category, probability)| (category.clone(), *probability))
            .ok_or("no probabilities")?;
        Ok(Verdict {
            settled: probability >= classifier.threshold,
            category,
            probability,
            probabilities,
            question: crate::describe::hash(&question(classifier).to_string()),
            neurons: units,
        })
    })();
    (verdict, units)
}

fn verdicts_file(state: &Path) -> PathBuf {
    state.join("classified.json")
}

/// The verdicts kept in the state folder, by picture.
pub fn verdicts(state: &Path) -> BTreeMap<String, Verdict> {
    std::fs::read(verdicts_file(state)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

pub fn keep(state: &Path, verdicts: &BTreeMap<String, Verdict>) -> std::io::Result<()> {
    crate::drive::write_durably(&verdicts_file(state), &serde_json::to_vec_pretty(verdicts).map_err(std::io::Error::other)?)
}

/// The hunt's untagged pictures the classifier was asked about and not sure of, marked as needing it.
pub fn mark(findings: &mut [crate::layout::Finding], verdicts: &BTreeMap<String, Verdict>) {
    for finding in findings.iter_mut() {
        if let crate::layout::Finding::Untagged { asset_id, file_name } = finding {
            if let Some(verdict) = verdicts.get(asset_id.as_str()).filter(|verdict| !verdict.settled) {
                *finding = crate::layout::Finding::NeedsClassifier {
                    asset_id: asset_id.clone(),
                    file_name: file_name.clone(),
                    best: verdict.category.clone(),
                    percent: (verdict.probability * 100.0).round() as u32,
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classifier() -> Classifier {
        Classifier {
            question: "Which kind of picture is this?".into(),
            categories: [("photos", "a photo taken with a camera"), ("screenshots", "a capture of a screen"), ("memes", "a picture with a joke")]
                .into_iter()
                .map(|(name, sentence)| (name.to_owned(), sentence.to_owned()))
                .collect(),
            threshold: 0.5,
            edge: 384,
        }
    }

    /// A response as the provider gives it (recorded from the model's schema; no call is made by the tests).
    fn response(probabilities: Value, tokens: u32) -> Value {
        json!({"result": {"model": "clef-flash", "answers": {"category": {"type": "choice", "choice": "x", "probabilities": probabilities, "confidence": 0.5}},
               "usage": {"input_tokens": tokens}}, "success": true})
    }

    #[test]
    fn the_request_is_one_closed_question_with_the_picture_before_the_facts() {
        let body = request(&classifier(), "taken: May 2024", Some(b"jpeg"));
        assert_eq!(body["model"], "clef-flash");
        assert_eq!(body["questions"]["category"]["type"], "choice");
        assert_eq!(body["questions"]["category"]["criteria"]["screenshots"], "a capture of a screen");
        assert_eq!(body["images"][0], json!({"content_type": "image/jpeg", "base64": "anBlZw=="}));
        assert!(request(&classifier(), "text", None).get("images").is_none());
    }

    #[test]
    fn a_verdict_settles_only_at_the_threshold() {
        let (sure, units) = check(&response(json!({"photos": 0.08, "screenshots": 0.9, "memes": 0.02}), 480), &classifier());
        let sure = sure.unwrap();
        assert_eq!((sure.category.as_str(), sure.settled), ("screenshots", true));
        assert!((units - 480.0 * INPUT_UNITS).abs() < 1e-9, "billed by input tokens");
        let (unsure, _) = check(&response(json!({"photos": 0.45, "screenshots": 0.35, "memes": 0.2}), 480), &classifier());
        let unsure = unsure.unwrap();
        assert_eq!((unsure.category.as_str(), unsure.settled), ("photos", false), "below the threshold: kept, never taken");
        assert!(check(&response(json!({"wallpapers": 1.0}), 480), &classifier()).0.is_err(), "outside the declared choices");
        assert!(check(&json!({"result": {"usage": {"input_tokens": 10}}}), &classifier()).0.is_err());
    }

    #[test]
    fn the_hunt_lists_an_unsure_picture_as_needing_the_classifier() {
        use crate::layout::Finding;
        let (unsure, _) = check(&response(json!({"photos": 0.45, "screenshots": 0.35, "memes": 0.2}), 480), &classifier());
        let verdicts: BTreeMap<String, Verdict> = [("a".to_owned(), unsure.unwrap())].into_iter().collect();
        let mut findings = vec![Finding::Untagged { asset_id: "a".into(), file_name: "a.jpg".into() }, Finding::Untagged { asset_id: "b".into(), file_name: "b.jpg".into() }];
        mark(&mut findings, &verdicts);
        assert_eq!(findings[0], Finding::NeedsClassifier { asset_id: "a".into(), file_name: "a.jpg".into(), best: "photos".into(), percent: 45 });
        assert!(matches!(findings[1], Finding::Untagged { .. }), "not asked yet");
    }

    #[test]
    fn pictures_are_billed_by_patches_and_reserved_before_the_call() {
        assert_eq!(picture_tokens(384, 288), 12.0 * 9.0 + 3.0, "the size measured: 111 tokens");
        assert_eq!(picture_tokens(100, 100), 8.0 * 8.0 + 3.0, "scaled up to about 65,000 pixels");
        assert_eq!(picture_tokens(4000, 3000), 1024.0, "scaled down to a megapixel, capped");
        let estimate = estimate(&classifier(), "taken: May 2024\nplace: unknown", 111.0);
        assert!(estimate > 1.0 && estimate < 2.5, "{estimate}");
    }
}
