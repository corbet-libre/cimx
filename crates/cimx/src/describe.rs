//! Describing pictures: one model call per picture (one per stack), within the daily meter, the description in the
//! picture's description field and the whole record in its key-value metadata (`cimx.describe`).
//!
//! Two seams, as declared data (`[describe]` in the declaration): a picture's category is an optional input (today
//! its first top folder tag, else `unknown`; later wherever a classifier puts it) and an optional output (a profile
//! field of kind `category`). The category's profile says whether the picture reaches the paid model at all, the
//! prompt, the answer's fields, and the templates of the description and of a name; what it leaves out is the
//! built-in default (the measured prompt p1). The order of work does not depend on the category: newest taken first.
//! A person's description is never overwritten: only an empty one, a camera's or app's placeholder, or exactly the
//! text this machinery wrote last (by its hash) is replaced.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use base64::Engine;
use chrono::{Datelike, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::declaration::{Declaration, FieldKind, Profile};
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

/// The built-in prompt (p1); `{language}` is replaced by the declared language.
pub const DEFAULT_PROMPT: &str = "You describe one picture from a private photo library so that it can be found by search and given a short file name.
You receive facts the gallery already knows: date, season, place, names of people, camera, and text read in the picture. Trust them. Never invent names, places or dates that are neither given nor plainly visible.
Answer with JSON only, in {language}:
- caption: one or two plain sentences, at most 200 characters, saying what is shown and where. Use a person's name only if it is listed under \"people named\"; otherwise say \"a man\", \"two children\" and so on.
- setting: one lowercase word for the kind of place shown (for example lake, mountains, street, kitchen, office, restaurant, beach, garden, browser, chat).
- subject: one or two lowercase words for the main subject (for example sunset, birthday, cat, pizza, train, invoice, map). Plain letters a-z only, no dates, never the words photo, picture, image or screenshot.
- keywords: 3 to 8 lowercase words or two-word phrases: objects, activity, scene, light, mood. No dates, no names.
- medium: one lowercase word for what the picture is (for example photo, screenshot, scan, drawing, render, meme).
- people: the number of people clearly visible (0 if none).";
/// The built-in description template.
pub const DEFAULT_DESCRIPTION: &str = "{caption}\nKeywords: {keywords}.";

/// The built-in fields (those of p1).
pub fn default_fields() -> BTreeMap<String, FieldKind> {
    [("caption", FieldKind::Text), ("setting", FieldKind::Word), ("subject", FieldKind::Words), ("keywords", FieldKind::Phrases), ("medium", FieldKind::Word), ("people", FieldKind::Count)]
        .into_iter()
        .map(|(name, kind)| (name.to_owned(), kind))
        .collect()
}

/// A profile with every part it left out taken from the built-in default.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub model: bool,
    pub prompt: String,
    pub fields: BTreeMap<String, FieldKind>,
    pub description: String,
    pub name: Option<String>,
    pub text_only_from: Option<usize>,
    pub max_tokens: u32,
}

pub fn resolve(profile: &Profile, language: &str) -> Resolved {
    Resolved {
        model: profile.model,
        prompt: profile.prompt.clone().unwrap_or_else(|| DEFAULT_PROMPT.to_owned()).replace("{language}", language),
        fields: profile.fields.clone().unwrap_or_else(default_fields),
        description: profile.description.clone().unwrap_or_else(|| DEFAULT_DESCRIPTION.to_owned()),
        name: profile.name.clone(),
        text_only_from: profile.text_only_from,
        max_tokens: profile.max_tokens,
    }
}

/// The category a picture comes with, today: its first top folder tag (in the declaration's order), else `unknown`.
pub fn category_of(declaration: &Declaration, tags: &BTreeSet<String>) -> String {
    declaration.folders.iter().map(|folder| folder.tag()).find(|tag| tags.contains(*tag)).unwrap_or("unknown").to_owned()
}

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

fn schema(fields: &BTreeMap<String, FieldKind>, categories: &[String]) -> Value {
    let properties: serde_json::Map<String, Value> = fields
        .iter()
        .map(|(name, kind)| {
            let rule = match kind {
                FieldKind::Text => json!({"type":"string","maxLength":240}),
                FieldKind::Word => json!({"type":"string","pattern":"^[a-z]{2,20}$"}),
                FieldKind::Words => json!({"type":"array","minItems":1,"maxItems":2,"items":{"type":"string","pattern":"^[a-z]{2,20}$"}}),
                FieldKind::Phrases => json!({"type":"array","minItems":3,"maxItems":8,"items":{"type":"string","maxLength":30}}),
                FieldKind::Count => json!({"type":"integer","minimum":0,"maximum":99}),
                FieldKind::Category => json!({"type":"string","enum": categories}),
            };
            (name.clone(), rule)
        })
        .collect();
    json!({"type":"object","additionalProperties":false,"required": fields.keys().collect::<Vec<_>>(),"properties": properties})
}

/// The request body. The retry (`strict = false`) asks for plain JSON at temperature 0: the one failure seen came from
/// the strict schema mode.
pub fn request(profile: &Resolved, categories: &[String], facts: &Facts, picture: Option<&[u8]>, strict: bool) -> Value {
    let mut content = vec![json!({"type":"text","text": format!("Facts the gallery already knows:\n{}", facts.lines())})];
    if let Some(bytes) = picture {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        content.push(json!({"type":"image_url","image_url":{"url": format!("data:image/jpeg;base64,{data}")}}));
    }
    let format = if strict {
        json!({"type":"json_schema","json_schema":{"name":"description","schema": schema(&profile.fields, categories),"strict":true}})
    } else {
        json!({"type":"json_object"})
    };
    json!({
        "messages": [{"role":"system","content": profile.prompt}, {"role":"user","content": content}],
        "response_format": format,
        "chat_template_kwargs": {"enable_thinking": false},
        "max_completion_tokens": profile.max_tokens,
        "temperature": if strict { 0.2 } else { 0.0 },
    })
}

/// The worst case of a call, reserved before it is made.
pub fn estimate(profile: &Resolved, facts: &Facts, picture: bool) -> f64 {
    let characters = (profile.prompt.len() + facts.lines().len()) as f64;
    (characters / 3.0 + if picture { PICTURE_TOKENS } else { 0.0 }) * INPUT_UNITS + f64::from(profile.max_tokens) * OUTPUT_UNITS
}

/// The model's answer: its fields by name.
pub type Answer = serde_json::Map<String, Value>;

fn word(text: &str) -> bool {
    (2..=20).contains(&text.len()) && text.chars().all(|character| character.is_ascii_lowercase())
}

/// The answer of a provider response, and the units it cost; an answer that hit the cap, is no JSON or breaks a
/// field's kind is an error (worth the one retry).
pub fn check(response: &Value, profile: &Resolved, categories: &[String]) -> (Result<Answer, String>, f64) {
    let result = response.get("result").unwrap_or(response);
    let usage = &result["usage"];
    let (input, output) = (usage["prompt_tokens"].as_f64().unwrap_or(0.0), usage["completion_tokens"].as_f64().unwrap_or(0.0));
    let units = usage["neurons"].as_f64().unwrap_or(input * INPUT_UNITS + output * OUTPUT_UNITS);
    let answer = (|| {
        if output >= f64::from(profile.max_tokens) {
            return Err("the answer ran to the cap".to_owned());
        }
        let content = result["choices"][0]["message"]["content"].as_str().ok_or("no answer text")?;
        let answer: Answer = serde_json::from_str(content.trim()).map_err(|error| format!("not the answer's JSON: {error}"))?;
        for (name, kind) in &profile.fields {
            let value = answer.get(name).ok_or_else(|| format!("no field {name}"))?;
            let items = || value.as_array().map(|items| items.iter().map(|item| item.as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>());
            let fits = match kind {
                FieldKind::Text => value.as_str().is_some_and(|text| !text.trim().is_empty() && text.len() <= 240),
                FieldKind::Word => value.as_str().is_some_and(word),
                // Name words: never a word that says nothing (photo, image, unknown, ...).
                FieldKind::Words => items().is_some_and(|items| (1..=2).contains(&items.len()) && items.iter().all(|item| word(item) && !DENIED.contains(&item.as_str()))),
                FieldKind::Phrases => items().is_some_and(|items| (3..=8).contains(&items.len()) && items.iter().all(|item| !item.is_empty() && item.len() <= 30)),
                FieldKind::Count => value.as_u64().is_some_and(|count| count <= 99),
                FieldKind::Category => value.as_str().is_some_and(|text| categories.iter().any(|category| category == text)),
            };
            if !fits {
                return Err(format!("the field {name} breaks its kind"));
            }
        }
        Ok(answer)
    })();
    (answer, units)
}

/// A template filled from an answer: `{field}`; a list is joined with ", ".
pub fn render(template: &str, answer: &Answer) -> String {
    let mut out = template.to_owned();
    for (name, value) in answer {
        let text = match value {
            Value::String(text) => text.trim().to_owned(),
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
            other => other.to_string(),
        };
        out = out.replace(&format!("{{{name}}}"), &text);
    }
    out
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
    /// The category the picture came with (the seam's input).
    pub category: String,
    /// The category the answer gave, where its profile asks for one (the seam's output).
    pub category_found: Option<String>,
    pub text_only: bool,
    pub facts: String,
    pub answer: Option<Answer>,
    /// The name the profile's template makes of the answer (renaming is a later step).
    pub name: Option<String>,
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

/// One picture of a run: planned (dry run), not sent (its profile keeps it from the model), or done.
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
        let category = category_of(declaration, &tags);
        let profile = resolve(&settings.profile(&category), &settings.language);
        let mut item = Item {
            id: asset.id.clone(),
            category: category.clone(),
            text_only: false,
            estimate: 0.0,
            members: members.get(&asset.id).map_or(0, Vec::len),
            status: "planned".to_owned(),
            neurons: 0.0,
        };
        if !profile.model {
            item.status = "not-sent".to_owned();
            run.items.push(item);
            continue;
        }
        let text: Vec<String> = client.asset_ocr(&asset.id).await.unwrap_or_default().into_iter().map(|read| read.text).collect();
        let facts = Facts {
            taken: asset.local_date_time,
            place: [asset.city.clone(), asset.country.clone()].into_iter().flatten().collect(),
            camera: crate::gallery::camera_of(&asset),
            text: text.join(" "),
        };
        item.text_only = profile.text_only_from.is_some_and(|least| facts.text.chars().count() >= least);
        item.estimate = estimate(&profile, &facts, !item.text_only);
        let Some(provider) = provider else {
            if planned + item.estimate > run.ceiling {
                break;
            }
            planned += item.estimate;
            run.items.push(item);
            continue;
        };
        let picture = if item.text_only { None } else { Some(client.thumbnail(&asset.id, immich_api::ThumbnailSize::Preview).await?.0.to_vec()) };
        let mut record = Record {
            v: 1,
            prompt: PROMPT.to_owned(),
            model: MODEL.to_owned(),
            category,
            category_found: None,
            text_only: item.text_only,
            facts: hash(&facts.lines()),
            answer: None,
            name: None,
            wrote: None,
            from: None,
            status: "failed".to_owned(),
            attempts: 0,
            neurons: 0.0,
            at: Utc::now().to_rfc3339(),
        };
        for strict in [true, false] {
            let Some(reservation) = meter.reserve(&format!("{}-{}", asset.id, record.attempts), item.estimate)? else { break };
            record.attempts += 1;
            let body = request(&profile, &settings.categories, &facts, picture.as_deref(), strict);
            let (answer, units) = match provider.call(&body).await {
                Ok(response) => check(&response, &profile, &settings.categories),
                Err(error) => (Err(error.to_string()), item.estimate),
            };
            meter.settle(&reservation, units)?;
            record.neurons += units;
            if let Ok(answer) = answer {
                record.category_found =
                    profile.fields.iter().find(|(_, kind)| **kind == FieldKind::Category).and_then(|(name, _)| answer.get(name)).and_then(Value::as_str).map(str::to_owned);
                record.name = profile.name.as_deref().map(|template| render(template, &answer));
                record.answer = Some(answer);
                record.status = "ok".to_owned();
                break;
            }
        }
        if record.attempts == 0 {
            break; // the meter is full for today
        }
        imbibe(client, &asset, &profile, &mut record, members.get(&asset.id).map(Vec::as_slice).unwrap_or_default()).await?;
        done.insert(asset.id.clone());
        crate::drive::write_durably(&done_file(state), &serde_json::to_vec(&done)?)?;
        item.status = record.status.clone();
        item.neurons = record.neurons;
        run.items.push(item);
    }
    Ok(run)
}

/// Write the description where it may be written (the picture and its stack's members) and the record of each.
async fn imbibe(client: &immich_api::Client, asset: &immich_api::Asset, profile: &Resolved, record: &mut Record, members: &[String]) -> anyhow::Result<()> {
    let text = record.answer.as_ref().map(|answer| render(&profile.description, answer));
    for id in std::iter::once(&asset.id).chain(members) {
        let current = if *id == asset.id { asset.description.clone() } else { client.asset(id).await.ok().and_then(|member| member.description) };
        let ours = client.asset_metadata_entry(id, METADATA_KEY).await.ok().and_then(|entry| entry.value["wrote"].as_str().map(str::to_owned));
        let mut own = record.clone();
        own.from = (*id != asset.id).then(|| asset.id.clone());
        if let Some(text) = &text {
            if may_write(current.as_deref(), ours.as_deref()) {
                client.update_asset(id, &immich_api::AssetChanges { description: Some(text.clone()), ..immich_api::AssetChanges::default() }).await?;
                own.wrote = Some(hash(text));
            } else {
                own.wrote = ours;
            }
        }
        client.set_asset_metadata(id, &[(METADATA_KEY.to_owned(), serde_json::to_value(&own)?)]).await?;
        if *id == asset.id {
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

    fn default_profile() -> Resolved {
        resolve(&Profile::default(), "English")
    }

    #[test]
    fn the_request_carries_the_facts_the_language_and_the_caps() {
        let profile = resolve(&Profile::default(), "German");
        let body = request(&profile, &[], &facts(""), Some(b"jpeg"), true);
        assert_eq!(body["max_completion_tokens"], 150);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(body["response_format"]["json_schema"]["schema"]["required"].as_array().unwrap().len(), 6);
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("JSON only, in German"));
        let user = &body["messages"][1]["content"];
        assert!(user[0]["text"].as_str().unwrap().contains("taken: August 2024, summer\nplace: Zug, Switzerland"));
        assert_eq!(user[1]["image_url"]["url"], "data:image/jpeg;base64,anBlZw==");
        let retry = request(&default_profile(), &[], &facts("Total due"), None, false);
        assert_eq!((retry["response_format"]["type"].as_str(), retry["temperature"].as_f64()), (Some("json_object"), Some(0.0)));
        assert_eq!(retry["messages"][1]["content"].as_array().unwrap().len(), 1, "text only: no picture");
        let (with, without) = (estimate(&default_profile(), &facts(""), true), estimate(&default_profile(), &facts(""), false));
        assert!(with > without && with < 15.0, "{with} {without}");
    }

    fn response(content: &str, output: u32, neurons: Option<f64>) -> Value {
        let mut usage = json!({"prompt_tokens": 630, "completion_tokens": output});
        if let Some(neurons) = neurons {
            usage["neurons"] = json!(neurons);
        }
        json!({"result": {"choices": [{"message": {"content": content}}], "usage": usage}, "success": true})
    }

    const GOOD: &str = r#"{"caption":"A wide view of mountains above a lake in Zug.","setting":"lake","subject":["mountains","lake"],"keywords":["mountains","lake","calm water"],"medium":"photo","people":0}"#;

    #[test]
    fn answers_are_checked_against_the_profile_and_their_cost_read() {
        let profile = default_profile();
        let (answer, units) = check(&response(GOOD, 114, Some(8.84)), &profile, &[]);
        let answer = answer.unwrap();
        assert_eq!(answer["setting"], "lake");
        assert!((units - 8.84).abs() < 1e-9);
        assert_eq!(render(&profile.description, &answer), "A wide view of mountains above a lake in Zug.\nKeywords: mountains, lake, calm water.");
        let (_, computed) = check(&response(GOOD, 100, None), &profile, &[]);
        assert!((computed - (630.0 * INPUT_UNITS + 100.0 * OUTPUT_UNITS)).abs() < 1e-9, "without the provider's count, the price list's");
        assert!(check(&response(&format!("{GOOD}      "), 150, Some(11.5)), &profile, &[]).0.is_err(), "ran to the cap");
        assert!(check(&response("{\"caption\":", 50, None), &profile, &[]).0.is_err());
        assert!(check(&response(&GOOD.replace("[\"mountains\",\"lake\"]", "[\"image\"]"), 100, None), &profile, &[]).0.is_err(), "a denied name word");
    }

    #[test]
    fn a_declared_profile_brings_its_own_fields_a_category_answer_and_a_name() {
        let declaration = Declaration::parse(
            "[[folders]]\nname = \"photos\"\n[[folders]]\nname = \"screenshots\"\n[describe]\ncategories = [\"document\", \"chat\"]\n\
             [describe.profiles.screenshots]\nprompt = \"Say what this screen is, in {language}.\"\n\
             fields = { app = \"word\", kind = \"category\", summary = \"text\" }\ndescription = \"{summary}\"\nname = \"{app} {kind}\"\n\
             [describe.profiles.unknown]\nmodel = false\n",
        )
        .unwrap();
        let tags = |items: &[&str]| items.iter().map(|item| item.to_string()).collect::<BTreeSet<String>>();
        assert_eq!(category_of(&declaration, &tags(&["screenshots", "photos"])), "photos", "the first top folder in the declaration's order");
        assert_eq!(category_of(&declaration, &tags(&[])), "unknown");
        assert!(!resolve(&declaration.describe.profile("unknown"), "English").model, "a category kept from the paid model");
        let screens = resolve(&declaration.describe.profile("screenshots"), "English");
        assert_eq!(screens.prompt, "Say what this screen is, in English.");
        let body = request(&screens, &declaration.describe.categories, &facts(""), None, true);
        assert_eq!(body["response_format"]["json_schema"]["schema"]["properties"]["kind"]["enum"], json!(["document", "chat"]));
        let answer = r#"{"app":"signal","kind":"chat","summary":"A chat about dinner plans."}"#;
        let (checked, _) = check(&response(answer, 40, Some(5.0)), &screens, &declaration.describe.categories);
        let checked = checked.unwrap();
        assert_eq!(render(screens.name.as_deref().unwrap(), &checked), "signal chat");
        assert_eq!(render(&screens.description, &checked), "A chat about dinner plans.");
        assert!(check(&response(&answer.replace("\"chat\",", "\"letter\","), 40, None), &screens, &declaration.describe.categories).0.is_err(), "outside the closed list");
    }

    #[test]
    fn a_persons_description_is_never_replaced() {
        let ours = "A lake.\nKeywords: a, b, c.";
        assert!(may_write(None, None));
        assert!(may_write(Some("  "), None));
        assert!(may_write(Some("Screenshot"), None), "a placeholder");
        assert!(may_write(Some(ours), Some(&hash(ours))), "our own last text");
        assert!(!may_write(Some("Our holiday, day 3"), None), "a person's text");
        assert!(!may_write(Some("Our holiday, day 3"), Some(&hash(ours))), "changed by a person since");
    }
}
