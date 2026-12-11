//! Describing pictures: one model call per picture (one per stack), within the daily meter, the caption in the
//! picture's description and the whole record in its key-value metadata (`cimx.describe`).
//!
//! The category of a picture picks its profile (declared data): which category comes from the declaration's closed
//! list, today by top folder tags; a classifier choosing from the same list can take that place later. The order of
//! work does not depend on it: newest taken first. A person's description is never overwritten: only an empty one, a
//! camera's or app's placeholder, or exactly the text this machinery wrote last (by its hash) is replaced.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use base64::Engine;
use chrono::{Datelike, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::declaration::{Declaration, Profile};
use crate::meter::Meter;

pub const PROMPT: &str = "p1";
pub const MODEL: &str = "@cf/google/gemma-4-26b-a4b-it";
pub const METADATA_KEY: &str = "cimx.describe";
/// Units per input and per output token (the provider's price list for the model).
const INPUT_UNITS: f64 = 9091.0 / 1_000_000.0;
const OUTPUT_UNITS: f64 = 27273.0 / 1_000_000.0;
/// The tokens a picture is billed as, whatever its size (measured: about 270).
const PICTURE_TOKENS: f64 = 300.0;
const DENIED: [&str; 7] = ["photo", "picture", "image", "screenshot", "unknown", "untitled", "misc"];
const PLACEHOLDERS: [&str; 3] = ["screenshot", "sony dsc", "olympus digital camera"];

/// What the Gallery knows of a picture, handed to the model so it need not guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub taken: NaiveDateTime,
    pub place: Vec<String>,
    pub camera: Option<String>,
    pub text: String,
}

fn season(month: u32) -> &'static str {
    match month {
        3..=5 => "spring",
        6..=8 => "summer",
        9..=11 => "autumn",
        _ => "winter",
    }
}

impl Facts {
    pub fn lines(&self) -> String {
        let month = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"]
            [self.taken.month0() as usize];
        let text: String = self.text.chars().take(400).collect();
        format!(
            "taken: {month} {}, {}\nplace: {}\npeople named: none\ncamera: {}\ntext read in the picture: {}",
            self.taken.year(),
            season(self.taken.month()),
            if self.place.is_empty() { "unknown".to_owned() } else { self.place.join(", ") },
            self.camera.as_deref().unwrap_or("unknown"),
            if text.is_empty() { "none".to_owned() } else { text }
        )
    }
}

fn system(language: &str) -> String {
    format!(
        "You describe one picture from a private photo library so that it can be found by search and given a short file name.\n\
You receive facts the gallery already knows: date, season, place, names of people, camera, and text read in the picture. Trust them. Never invent names, places or dates that are neither given nor plainly visible.\n\
Answer with JSON only, in {language}:\n\
- caption: one or two plain sentences, at most 200 characters, saying what is shown and where. Use a person's name only if it is listed under \"people named\"; otherwise say \"a man\", \"two children\" and so on.\n\
- setting: one lowercase word for the kind of place shown (for example lake, mountains, street, kitchen, office, restaurant, beach, garden, browser, chat).\n\
- subject: one or two lowercase words for the main subject (for example sunset, birthday, cat, pizza, train, invoice, map). Plain letters a-z only, no dates, never the words photo, picture, image or screenshot.\n\
- keywords: 3 to 8 lowercase words or two-word phrases: objects, activity, scene, light, mood. No dates, no names.\n\
- medium: one lowercase word for what the picture is (for example photo, screenshot, scan, drawing, render, meme).\n\
- people: the number of people clearly visible (0 if none)."
    )
}

fn schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["caption","setting","subject","keywords","medium","people"],
        "properties":{
            "caption":{"type":"string","maxLength":240},
            "setting":{"type":"string","pattern":"^[a-z]{2,20}$"},
            "subject":{"type":"array","minItems":1,"maxItems":2,"items":{"type":"string","pattern":"^[a-z]{2,20}$"}},
            "keywords":{"type":"array","minItems":3,"maxItems":8,"items":{"type":"string","maxLength":30}},
            "medium":{"type":"string","pattern":"^[a-z]{3,15}$"},
            "people":{"type":"integer","minimum":0,"maximum":99}}})
}

/// The request body. The retry (`strict = false`) asks for plain JSON at temperature 0: the one failure seen came from
/// the strict schema mode.
pub fn request(language: &str, facts: &Facts, picture: Option<&[u8]>, max_tokens: u32, strict: bool) -> Value {
    let mut content = vec![json!({"type":"text","text": format!("Facts the gallery already knows:\n{}", facts.lines())})];
    if let Some(bytes) = picture {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        content.push(json!({"type":"image_url","image_url":{"url": format!("data:image/jpeg;base64,{data}")}}));
    }
    let format = if strict {
        json!({"type":"json_schema","json_schema":{"name":"description","schema": schema(),"strict":true}})
    } else {
        json!({"type":"json_object"})
    };
    json!({
        "messages": [{"role":"system","content": system(language)}, {"role":"user","content": content}],
        "response_format": format,
        "chat_template_kwargs": {"enable_thinking": false},
        "max_completion_tokens": max_tokens,
        "temperature": if strict { 0.2 } else { 0.0 },
    })
}

/// The worst case of a call, reserved before it is made.
pub fn estimate(facts: &Facts, picture: bool, max_tokens: u32, language: &str) -> f64 {
    let characters = (system(language).len() + facts.lines().len()) as f64;
    (characters / 3.0 + if picture { PICTURE_TOKENS } else { 0.0 }) * INPUT_UNITS + f64::from(max_tokens) * OUTPUT_UNITS
}

/// The model's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub caption: String,
    pub setting: String,
    pub subject: Vec<String>,
    pub keywords: Vec<String>,
    pub medium: String,
    pub people: u32,
}

fn word(text: &str, low: usize, high: usize) -> bool {
    (low..=high).contains(&text.len()) && text.chars().all(|character| character.is_ascii_lowercase())
}

/// The answer of a provider response, and the units it cost; an answer that hit the cap, is no JSON or breaks the
/// schema or the deny list is an error (worth the one retry).
pub fn check(response: &Value, max_tokens: u32) -> (Result<Answer, String>, f64) {
    let result = response.get("result").unwrap_or(response);
    let usage = &result["usage"];
    let (input, output) = (usage["prompt_tokens"].as_f64().unwrap_or(0.0), usage["completion_tokens"].as_f64().unwrap_or(0.0));
    let units = usage["neurons"].as_f64().unwrap_or(input * INPUT_UNITS + output * OUTPUT_UNITS);
    let answer = (|| {
        if output >= f64::from(max_tokens) {
            return Err("the answer ran to the cap".to_owned());
        }
        let content = result["choices"][0]["message"]["content"].as_str().ok_or("no answer text")?;
        let answer: Answer = serde_json::from_str(content.trim()).map_err(|error| format!("not the answer's JSON: {error}"))?;
        let words_ok = word(&answer.setting, 2, 20) && word(&answer.medium, 3, 15) && (1..=2).contains(&answer.subject.len()) && answer.subject.iter().all(|subject| word(subject, 2, 20));
        if !words_ok || !(3..=8).contains(&answer.keywords.len()) || answer.caption.is_empty() || answer.caption.len() > 240 {
            return Err("the answer breaks the schema".to_owned());
        }
        if DENIED.contains(&answer.setting.as_str()) || answer.subject.iter().any(|subject| DENIED.contains(&subject.as_str())) {
            return Err("a denied word as setting or subject".to_owned());
        }
        Ok(answer)
    })();
    (answer, units)
}

/// The description written for an answer: the caption, then its keywords.
pub fn description_of(answer: &Answer) -> String {
    format!("{}\nKeywords: {}.", answer.caption.trim(), answer.keywords.join(", "))
}

/// A stable short hash of a text (FNV-1a, 64 bits), to know our own text again.
pub fn hash(text: &str) -> String {
    let mut value: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        value ^= u64::from(byte);
        value = value.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{value:016x}")
}

/// Whether the description may be replaced: empty, a placeholder, or exactly the text we wrote last.
pub fn may_write(current: Option<&str>, ours: Option<&str>) -> bool {
    match current.map(str::trim).filter(|text| !text.is_empty()) {
        None => true,
        Some(text) => PLACEHOLDERS.contains(&text.to_lowercase().as_str()) || ours.is_some_and(|ours| ours == hash(text)),
    }
}

/// The record kept in the picture's key-value metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub v: u32,
    pub prompt: String,
    pub model: String,
    pub category: String,
    pub text_only: bool,
    pub facts: String,
    pub answer: Option<Answer>,
    pub wrote: Option<String>,
    pub from: Option<String>,
    pub status: String,
    pub attempts: u32,
    pub neurons: f64,
    pub at: String,
}

/// The provider: its account and token.
pub struct Provider {
    pub account: String,
    pub token: String,
}

impl Provider {
    async fn call(&self, body: &Value) -> anyhow::Result<Value> {
        let url = format!("https://api.cloudflare.com/client/v4/accounts/{}/ai/run/{MODEL}", self.account);
        Ok(reqwest::Client::new().post(url).bearer_auth(&self.token).json(body).send().await?.error_for_status()?.json().await?)
    }
}

/// One picture of a run: planned (dry run) or done.
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: String,
    pub category: String,
    pub text_only: bool,
    pub estimate: f64,
    pub members: usize,
    pub status: String,
    pub neurons: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Run {
    pub items: Vec<Item>,
    pub waiting: usize,
    pub used_today: f64,
    pub ceiling: f64,
}

fn done_file(state: &Path) -> std::path::PathBuf {
    state.join("described.json")
}

/// The pictures this machinery described, as kept in the state folder.
pub fn described(state: &Path) -> BTreeSet<String> {
    std::fs::read(done_file(state)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Describe up to `limit` pictures, newest taken first, within the meter. Without `provider` it is a dry run: it
/// reads the Gallery and plans, and makes no call to the provider and writes nothing.
pub async fn run(client: &immich_api::Client, declaration: &Declaration, state: &Path, limit: usize, provider: Option<&Provider>) -> anyhow::Result<Run> {
    let settings = &declaration.describe;
    let meter = Meter::new(state, f64::from(settings.neurons_per_day));
    let library = crate::gallery::read_library(client, false).await?;
    let mut done = described(state);
    // One description per stack: its primary's; the members share it.
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    let mut not_primary: BTreeSet<String> = BTreeSet::new();
    for stack in client.stacks(None).await? {
        let others: Vec<String> = stack.assets.iter().map(|asset| asset.id.clone()).filter(|id| *id != stack.primary_asset_id).collect();
        not_primary.extend(others.iter().cloned());
        members.insert(stack.primary_asset_id.clone(), others);
    }
    let mut stills: Vec<immich_api::Asset> = client
        .search_all_assets(&immich_api::AssetQuery::default(), 1000)
        .await?
        .into_iter()
        .filter(|asset| {
            asset.kind == immich_api::AssetKind::Image
                && !asset.is_trashed
                && matches!(asset.visibility, immich_api::Visibility::Timeline | immich_api::Visibility::Archive)
                && !not_primary.contains(&asset.id)
                && !done.contains(&asset.id)
        })
        .collect();
    stills.sort_by(|left, right| right.local_date_time.cmp(&left.local_date_time).then_with(|| left.id.cmp(&right.id)));
    let mut run = Run { waiting: stills.len(), used_today: meter.used_today(), ceiling: meter.ceiling(), items: Vec::new() };
    let mut planned = run.used_today;
    for asset in stills.into_iter().take(limit) {
        let tags = library.pictures.get(&asset.id).map(|picture| picture.tags.clone()).unwrap_or_default();
        let category = settings.category(&tags).to_owned();
        let profile: Profile = settings.profile(&category);
        let text: Vec<String> = client.asset_ocr(&asset.id).await.unwrap_or_default().into_iter().map(|read| read.text).collect();
        let facts = Facts {
            taken: asset.local_date_time,
            place: [asset.city.clone(), asset.country.clone()].into_iter().flatten().collect(),
            camera: crate::gallery::camera_of(&asset),
            text: text.join(" "),
        };
        let text_only = profile.text_only_from.is_some_and(|least| facts.text.chars().count() >= least);
        let estimate = estimate(&facts, !text_only, profile.max_tokens, &settings.language);
        let mut item = Item {
            id: asset.id.clone(),
            category: category.clone(),
            text_only,
            estimate,
            members: members.get(&asset.id).map_or(0, Vec::len),
            status: "planned".to_owned(),
            neurons: 0.0,
        };
        let Some(provider) = provider else {
            if planned + estimate > run.ceiling {
                break;
            }
            planned += estimate;
            run.items.push(item);
            continue;
        };
        let picture = if text_only { None } else { Some(client.thumbnail(&asset.id, immich_api::ThumbnailSize::Preview).await?.0.to_vec()) };
        let mut record = Record {
            v: 1,
            prompt: PROMPT.to_owned(),
            model: MODEL.to_owned(),
            category,
            text_only,
            facts: hash(&facts.lines()),
            answer: None,
            wrote: None,
            from: None,
            status: "failed".to_owned(),
            attempts: 0,
            neurons: 0.0,
            at: Utc::now().to_rfc3339(),
        };
        for strict in [true, false] {
            let Some(reservation) = meter.reserve(&format!("{}-{}", asset.id, record.attempts), estimate)? else { break };
            record.attempts += 1;
            let body = request(&settings.language, &facts, picture.as_deref(), profile.max_tokens, strict);
            let (answer, units) = match provider.call(&body).await {
                Ok(response) => check(&response, profile.max_tokens),
                Err(error) => (Err(error.to_string()), estimate),
            };
            meter.settle(&reservation, units)?;
            record.neurons += units;
            if let Ok(answer) = answer {
                record.answer = Some(answer);
                record.status = "ok".to_owned();
                break;
            }
        }
        if record.attempts == 0 {
            break; // the meter is full for today
        }
        imbibe(client, &asset, &mut record, members.get(&asset.id).map(Vec::as_slice).unwrap_or_default()).await?;
        done.insert(asset.id.clone());
        crate::drive::write_durably(&done_file(state), &serde_json::to_vec(&done)?)?;
        item.status = record.status.clone();
        item.neurons = record.neurons;
        run.items.push(item);
    }
    Ok(run)
}

/// Write the description where it may be written (the picture and its stack's members) and the record of each.
async fn imbibe(client: &immich_api::Client, asset: &immich_api::Asset, record: &mut Record, members: &[String]) -> anyhow::Result<()> {
    let text = record.answer.as_ref().map(description_of);
    for (id, current) in std::iter::once((asset.id.clone(), asset.description.clone())).chain(members.iter().map(|id| (id.clone(), None))) {
        let current = match id == asset.id {
            true => current,
            false => client.asset(&id).await.ok().and_then(|member| member.description),
        };
        let ours = client.asset_metadata_entry(&id, METADATA_KEY).await.ok().and_then(|entry| entry.value["wrote"].as_str().map(str::to_owned));
        let mut own = record.clone();
        own.from = (id != asset.id).then(|| asset.id.clone());
        if let Some(text) = &text {
            if may_write(current.as_deref(), ours.as_deref()) {
                client.update_asset(&id, &immich_api::AssetChanges { description: Some(text.clone()), ..immich_api::AssetChanges::default() }).await?;
                own.wrote = Some(hash(text));
            } else {
                own.wrote = ours;
            }
        }
        client.set_asset_metadata(&id, &[(METADATA_KEY.to_owned(), serde_json::to_value(&own)?)]).await?;
        if id == asset.id {
            *record = own;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn facts(text: &str) -> Facts {
        Facts {
            taken: NaiveDate::from_ymd_opt(2024, 8, 14).unwrap().and_hms_opt(18, 0, 0).unwrap(),
            place: vec!["Zug".into(), "Switzerland".into()],
            camera: Some("Apple iPhone 12".into()),
            text: text.into(),
        }
    }

    #[test]
    fn the_request_carries_the_facts_the_language_and_the_caps() {
        let body = request("German", &facts(""), Some(b"jpeg"), 150, true);
        assert_eq!(body["max_completion_tokens"], 150);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("JSON only, in German"));
        let user = &body["messages"][1]["content"];
        assert!(user[0]["text"].as_str().unwrap().contains("taken: August 2024, summer\nplace: Zug, Switzerland"));
        assert_eq!(user[1]["image_url"]["url"], "data:image/jpeg;base64,anBlZw==");
        let retry = request("English", &facts("Total due"), None, 150, false);
        assert_eq!((retry["response_format"]["type"].as_str(), retry["temperature"].as_f64()), (Some("json_object"), Some(0.0)));
        assert_eq!(retry["messages"][1]["content"].as_array().unwrap().len(), 1, "text only: no picture");
        let (with, without) = (estimate(&facts(""), true, 150, "English"), estimate(&facts(""), false, 150, "English"));
        assert!(with > without && with < 15.0, "{with} {without}");
    }

    fn response(content: &str, output: u32, neurons: Option<f64>) -> Value {
        let mut usage = json!({"prompt_tokens": 630, "completion_tokens": output});
        if let Some(neurons) = neurons {
            usage["neurons"] = json!(neurons);
        }
        json!({"result": {"choices": [{"message": {"content": content}}], "usage": usage}, "success": true})
    }

    #[test]
    fn answers_are_checked_and_their_cost_read() {
        let good = r#"{"caption":"A wide view of mountains above a lake in Zug.","setting":"lake","subject":["mountains","lake"],"keywords":["mountains","lake","calm water"],"medium":"photo","people":0}"#;
        let (answer, units) = check(&response(good, 114, Some(8.84)), 150);
        assert_eq!(answer.unwrap().setting, "lake");
        assert!((units - 8.84).abs() < 1e-9);
        let (_, computed) = check(&response(good, 100, None), 150);
        assert!((computed - (630.0 * INPUT_UNITS + 100.0 * OUTPUT_UNITS)).abs() < 1e-9, "without the provider's count, the price list's");
        assert!(check(&response(&format!("{good}      "), 150, Some(11.5)), 150).0.is_err(), "ran to the cap");
        assert!(check(&response("{\"caption\":", 50, None), 150).0.is_err());
        assert!(check(&response(&good.replace("\"lake\",\"subject\"", "\"image\",\"subject\""), 100, None), 150).0.is_err(), "denied word");
    }

    #[test]
    fn a_persons_description_is_never_replaced() {
        let answer = Answer { caption: "A lake.".into(), setting: "lake".into(), subject: vec!["lake".into()], keywords: vec!["a".into(), "b".into(), "c".into()], medium: "photo".into(), people: 0 };
        let ours = description_of(&answer);
        assert_eq!(ours, "A lake.\nKeywords: a, b, c.");
        assert!(may_write(None, None));
        assert!(may_write(Some("  "), None));
        assert!(may_write(Some("Screenshot"), None), "a placeholder");
        assert!(may_write(Some(&ours), Some(&hash(&ours))), "our own last text");
        assert!(!may_write(Some("Our holiday, day 3"), None), "a person's text");
        assert!(!may_write(Some("Our holiday, day 3"), Some(&hash(&ours))), "changed by a person since");
    }
}
