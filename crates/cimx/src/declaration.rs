//! The declaration: which folders the root shows, which tags each level of a folder is made of, and what a delete or a
//! duplicate does there.
//!
//! A plain TOML file, read and written by tools (renaming a tag folder rewrites it). Tags are plain labels: a tag is
//! never a path. Each top folder stands for one tag; below it, each level is one kind of tag, in the declared order.
//!
//! ```toml
//! [kinds.device]
//! tags = ["laptop", "desktop"]
//!
//! [kinds.year]
//! tags = ["2025", "2026"]
//!
//! [[folders]]
//! name = "screenshots"
//! levels = ["device", "year"]
//! delete = "tag"
//! duplicates = "refuse"
//! ```

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// The whole declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    /// The kind of media this tree shows: a tree shows images only or videos only. A second tree for the other media
    /// is a second declaration file (and a second mount); one keeper can serve both.
    #[serde(default, skip_serializing_if = "Media::is_image")]
    pub media: Media,
    /// The kinds of tag, by name, each with its tags in the order their folders are listed.
    #[serde(default)]
    pub kinds: BTreeMap<String, Kind>,
    /// The folders at the root, in order.
    pub folders: Vec<TopFolder>,
    /// Rules that give a picture without any top folder's tag its first tags; the first that matches applies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    /// Albums that say where a picture came from (a phone's system albums): never shown as album folders, never
    /// listed by the hunt, and read first by the keeper. Names match without case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_albums: Vec<SourceAlbum>,
    /// How pictures are described.
    #[serde(default)]
    pub describe: Describe,
    /// The levels whose values machines propose from the descriptions (`photos` by theme, say). A proposal is only
    /// ever a proposal: a value is used once a person declares it among the kind's tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub themes: Vec<Themes>,
    /// The names operating systems and apps give their own folders in the Pictures folder, each sent at the root to
    /// the top folder its pictures belong in; none declared: the built-in set ([`crate::case::default_aliases`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<crate::case::Alias>,
}

/// The kind of media a tree shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Media {
    /// Still pictures (the default). A Live Photo's hidden video half is never shown on its own.
    #[default]
    Image,
    /// Videos.
    Video,
}

impl Media {
    pub fn is_image(&self) -> bool {
        *self == Media::Image
    }

    /// The Gallery's asset kind for it.
    pub fn kind(self) -> immich_api::AssetKind {
        match self {
            Media::Image => immich_api::AssetKind::Image,
            Media::Video => immich_api::AssetKind::Video,
        }
    }
}

/// One level whose values are proposed by machine: the top folder, the kind of its level, and how many values a
/// proposal offers at most, each held by at least `least` of the folder's described pictures (a share, 0 to 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Themes {
    pub folder: String,
    pub kind: String,
    #[serde(default = "default_theme_count")]
    pub max: usize,
    #[serde(default = "default_theme_share")]
    pub least: f64,
}

fn default_theme_count() -> usize {
    12
}

fn default_theme_share() -> f64 {
    0.02
}

impl Eq for Themes {}

/// How pictures are described: the language, the daily ceiling, and per category a profile.
///
/// Order-neutral seams: a picture's category is an optional input (today the first top folder tag it carries, else
/// `unknown`; later wherever a classifier puts it) and an optional output (a profile field of kind `category`). Each
/// category's profile says whether its pictures reach the paid model at all, the prompt, the answer's fields, and how
/// the description and a name are put together from them. A category without a profile uses `default`, and a
/// `default` not declared is the built-in one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Describe {
    /// The language of captions and keywords.
    #[serde(default = "default_language")]
    pub language: String,
    /// The provider's units a day, at most.
    #[serde(default = "default_ceiling")]
    pub neurons_per_day: u32,
    /// The categories a field of kind `category` may answer (a closed list); empty: no such field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, Profile>,
    /// Free rules that settle a picture's category from its metadata, first match wins (after the owner's own top
    /// folder tag, before any classifier).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub classify: Vec<ClassifyRule>,
    /// Where descriptions come from, tried in this order (default: `workers`, the hosted model, under the daily meter).
    /// The mechanism also takes `local`, an OpenAI-compatible address, which nothing declares by default.
    #[serde(default = "default_endpoints")]
    pub endpoints: Vec<Endpoint>,
    /// The address of the local endpoint (`http://host:port/v1/chat/completions`) and its model's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<Local>,
    /// How names are written.
    #[serde(default)]
    pub names: NameRules,
    /// The paid classifier for pictures no free step settles; none declared: such pictures wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier: Option<Classifier>,
}

/// The classifier: one closed question over the declared categories, answered with a probability for each, the
/// picture at `edge` pixels. Below `threshold` the picture is not guessed: it stays unsettled and the hunt lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Classifier {
    /// The question, in plain words.
    #[serde(default = "default_question")]
    pub question: String,
    /// The choices: each a top folder's tag, with one sentence saying what belongs there.
    pub categories: BTreeMap<String, String>,
    /// The least probability that settles a picture.
    #[serde(default = "default_threshold")]
    pub threshold: f64,
    /// The long edge of the picture sent.
    #[serde(default = "default_classifier_edge")]
    pub edge: u32,
}

impl Eq for Classifier {}

fn default_question() -> String {
    "Which kind of picture is this?".to_owned()
}

fn default_threshold() -> f64 {
    0.5
}

fn default_classifier_edge() -> u32 {
    384
}

impl Default for Describe {
    fn default() -> Describe {
        Describe {
            language: default_language(),
            neurons_per_day: default_ceiling(),
            categories: Vec::new(),
            profiles: BTreeMap::new(),
            classify: Vec::new(),
            endpoints: default_endpoints(),
            local: None,
            names: NameRules::default(),
            classifier: None,
        }
    }
}

/// The parts of a name that come from the Gallery rather than from the answer.
pub const FACT_PARTS: [&str; 2] = ["city", "people_named"];

/// The field of kind `level` that answers from the kind `theme` is called `level_theme`.
pub const LEVEL_PREFIX: &str = "level_";

/// A free rule for a picture's category: every condition given must hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifyRule {
    pub category: String,
    /// Its metadata names a camera (`true`) or none (`false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<bool>,
    /// Its original file name starts with this, case ignored (`ccti_`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Its original file name contains this, case ignored (`screenshot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A picture this rule matches is our own, whatever album it was saved from: it is never "received", so a folder of
    /// our own pictures takes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ours: bool,
    /// The classifier may overrule this rule when it is sure: the rule's category is used only when the classifier is
    /// not (and at once when no classifier is declared).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub soft: bool,
}

/// A source of descriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Endpoint {
    Local,
    Workers,
}

fn default_endpoints() -> Vec<Endpoint> {
    vec![Endpoint::Workers]
}

/// The local, OpenAI-compatible endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Local {
    pub url: String,
    pub model: String,
}

/// How a name is written from its parts: words joined by `_`, lowercase, at most `max_words`; a hyphen inside a part
/// becomes `_` unless the word is in `hyphenated`; words in `drop` are left out; a city is cut before a connector word
/// (`frankfurt am main` -> `frankfurt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NameRules {
    #[serde(default = "default_max_words")]
    pub max_words: usize,
    #[serde(default = "default_drop")]
    pub drop: Vec<String>,
    #[serde(default)]
    pub hyphenated: Vec<String>,
    #[serde(default = "default_connectors")]
    pub connectors: Vec<String>,
    /// The most words one part gives a name (a free text part, a printed title, is not cut).
    #[serde(default = "default_part_words")]
    pub part_words: usize,
    /// The fewest words of a name: a shorter one is filled from the answer's keywords.
    #[serde(default = "default_least_words")]
    pub least_words: usize,
    /// The words of file names that machines give (cameras, phones, messengers, screenshot tools, generators): a file
    /// name made only of these, digits and hexadecimal runs was given by no person, and gets the composed name.
    #[serde(default = "default_machine_words")]
    pub machine_words: Vec<String>,
}

fn default_machine_words() -> Vec<String> {
    [
        "img", "image", "dsc", "dscn", "dscf", "pxl", "mvimg", "vid", "video", "mov", "photo", "pic", "camphoto", "camvideo", "camera", "batch", "screenshot",
        "screen", "shot", "recording", "screenrecording", "from", "at", "incoming", "ccti", "wa", "whatsapp", "signal", "telegram", "edited", "copy", "gopr",
        "dji", "pano", "burst", "live", "export", "scan", "e",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn default_part_words() -> usize {
    2
}

fn default_least_words() -> usize {
    2
}

impl Default for NameRules {
    fn default() -> NameRules {
        NameRules {
            max_words: default_max_words(),
            drop: default_drop(),
            hyphenated: Vec::new(),
            connectors: default_connectors(),
            part_words: default_part_words(),
            least_words: default_least_words(),
            machine_words: default_machine_words(),
        }
    }
}

fn default_max_words() -> usize {
    4
}

fn default_drop() -> Vec<String> {
    ["unknown", "indoor", "object", "scene", "various", "photo", "image", "app"].map(str::to_owned).to_vec()
}

fn default_connectors() -> Vec<String> {
    ["am", "an", "bei", "im", "ob", "upon", "on", "sur"].map(str::to_owned).to_vec()
}

fn default_language() -> String {
    "English".to_owned()
}

fn default_ceiling() -> u32 {
    2000
}

fn yes() -> bool {
    true
}

/// The kinds of an answer's field, each with its check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    /// Plain text, at most 240 characters.
    Text,
    /// One lowercase word, a to z, 2 to 20 letters.
    Word,
    /// One or two such words, separated by a space.
    Words,
    /// 3 to 8 lowercase words or short phrases.
    Phrases,
    /// A number from 0 to 99.
    Count,
    /// One of the declared categories.
    Category,
    /// A value of a kind, named by the field: the field `level_theme` answers a value of the kind `theme`. One of the
    /// kind's tags, a closed list the prompt states; an answer outside it becomes the kind's catch-all.
    Level,
}

/// How the pictures of one category are described. Every part left out takes the built-in default's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Whether its pictures reach the paid model at all.
    #[serde(default = "yes")]
    pub model: bool,
    /// The system prompt; `{language}` is replaced by the declared language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The answer's fields and their kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, FieldKind>>,
    /// The description written from the fields: `{field}`, a list field joined with ", ".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// How a name is put together from the picture's stored parts: in order, each slot the first of its parts that
    /// is known (`[["people_named"], ["city", "setting"], ["event", "subject"]]`). The parts are the answer's fields
    /// and the Gallery's facts (`city`, `people_named`); the name is composed by code and can be recomposed later.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub name: Vec<Vec<String>>,
    /// With at least this many characters of text the Gallery read in the picture, the picture itself is not sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_only_from: Option<usize>,
    /// The answer's token cap.
    #[serde(default = "default_tokens")]
    pub max_tokens: u32,
}

impl Default for Profile {
    fn default() -> Profile {
        Profile { model: true, prompt: None, fields: None, description: None, name: Vec::new(), text_only_from: None, max_tokens: default_tokens() }
    }
}

fn default_tokens() -> u32 {
    150
}

impl Declaration {
    /// Whether the top folder of this tag takes our own pictures only.
    pub fn ours_only(&self, tag: &str) -> bool {
        self.folders.iter().any(|folder| folder.tag() == tag && folder.ours_only)
    }
}

impl Describe {
    /// The profile of a category, else `default`, else the built-in one.
    pub fn profile(&self, category: &str) -> Profile {
        self.profiles.get(category).or_else(|| self.profiles.get("default")).cloned().unwrap_or_default()
    }
}

/// An album that signals where its pictures came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceAlbum {
    /// The album's name, as the phone gives it (matched without case).
    pub album: String,
    /// The top folder's tag its pictures get (`photos` for the phone's own camera), if it says one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Level values its pictures get as well (the device of the phone's screenshots).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// `false`: its pictures were received, not made by us, whatever their metadata says; without a category, the
    /// free rules then stop and the classifier decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ours: Option<bool>,
    /// A fallback: used only when no free rule and no classifier answer places the picture (a phone's `Recently Saved`
    /// holds what an app saved, so it says little). It still marks the picture received when `ours = false`, unless a
    /// rule declared `ours` matches it. Needs a category: that is where such a picture goes in the end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
}

/// A rule for pictures without any top folder's tag: every condition given must hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// The tags it gives; at least one is a top folder's.
    pub tags: Vec<String>,
    /// The picture's metadata names a camera (`true`), or names none (`false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<bool>,
    /// The original file name starts with this, case ignored (`img_`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// The original file name contains this, case ignored (`screenshot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A picture this rule matches is our own, whatever album it was saved from (see [`ClassifyRule::ours`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ours: bool,
    /// The classifier may overrule this rule when it is sure (see [`ClassifyRule::soft`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub soft: bool,
}

/// Where a kind's value can be read from the picture itself, to complete a top folder declared `complete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Derive {
    /// The year it was taken, four digits (`2026`).
    Year,
    /// The month it was taken, two digits (`01` to `12`).
    Month,
    /// The camera named in its metadata, matched against the kind's `cameras`.
    Camera,
}

/// A kind of tag: the values one level of a layout can take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kind {
    pub tags: Vec<String>,
    /// The name a value's folder shows, where it is not the tag itself (per tag): a tag means one thing in the whole
    /// declaration, a folder name only has to be unique among its siblings, so two kinds may both show `other` or
    /// `food` while their tags (`other_theme`, `dining`) stay apart.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, String>,
    /// Where the value can be read from the picture itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derive: Option<Derive>,
    /// With `derive = "camera"`: per tag, the camera names (make and model, case ignored, contained) that mean it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cameras: BTreeMap<String, Vec<String>>,
    /// The catch-all: one of `tags`. A picture in a `complete` folder that has no value of this level (nothing can be
    /// read from it, nothing described it yet) gets it last, so no level holds a picture back; the keeper takes it off
    /// again when a specific value arrives, so it is never sticky.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catchall: Option<String>,
}

impl Kind {
    /// The name the folder of the value `tag` shows: its declared name, else the tag.
    pub fn shown<'a>(&'a self, tag: &'a str) -> &'a str {
        self.names.get(tag).map_or(tag, String::as_str)
    }

    /// The tag whose folder shows `name` (case ignored), if one does.
    pub fn tag_shown_as(&self, name: &str) -> Option<&str> {
        self.tags.iter().map(String::as_str).find(|tag| crate::case::same(self.shown(tag), name))
    }
}

/// A folder at the root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopFolder {
    /// The folder's name.
    pub name: String,
    /// The tag the folder stands for; its name when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// The kind of tag of each level below it, from the top down.
    #[serde(default)]
    pub levels: Vec<String>,
    /// What deleting a file in this folder does.
    #[serde(default)]
    pub delete: DeleteMode,
    /// What putting in a file the library already holds does.
    #[serde(default)]
    pub duplicates: DuplicateMode,
    /// What a picture whose tags skip a level gets.
    #[serde(default)]
    pub gaps: GapMode,
    /// Every picture here carries a value of every level: the keeper fills the missing ones it can read from the
    /// picture itself (`derive` of the kind), and the hunt lists the rest.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub complete: bool,
    /// Only our own pictures: a received one (from a source album declared `ours = false`) is never placed here,
    /// whatever the classifier calls it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ours_only: bool,
}

impl TopFolder {
    /// The tag this folder stands for.
    pub fn tag(&self) -> &str {
        self.tag.as_deref().unwrap_or(&self.name)
    }

    /// The levels whose values are subfolders of a folder whose deepest tag is of level `after` (`None` for the top
    /// folder itself): the next level, or with `skip` every later one.
    pub fn next_levels(&self, after: Option<usize>) -> std::ops::Range<usize> {
        let first = after.map_or(0, |level| level + 1).min(self.levels.len());
        match self.gaps {
            GapMode::Strict => first..(first + 1).min(self.levels.len()),
            GapMode::Skip => first..self.levels.len(),
        }
    }
}

/// What a picture whose tags skip a level gets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GapMode {
    /// It is not placed in this top folder: the tags are at fault, and the hunt lists it.
    #[default]
    Strict,
    /// The missing level is skipped: it shows under the next level it has. A folder then stands for its tags and none
    /// of the kinds it skipped.
    Skip,
}

/// What deleting a file does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeleteMode {
    /// The picture goes to the trash, so it leaves every folder.
    #[default]
    Picture,
    /// Only this folder's tag comes off; the picture stays wherever else it shows.
    Tag,
}

/// What putting in a file the library already holds does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DuplicateMode {
    /// The existing picture gets the folder's tags.
    #[default]
    Add,
    /// The file is refused.
    Refuse,
}

/// Why a declaration cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeclarationError {
    #[error("not a valid declaration: {0}")]
    Unparsable(String),
    #[error("the declaration has no folders")]
    NoFolders,
    #[error("`{0}` cannot be a folder or tag name: it must be a non-empty file name without `/`")]
    BadName(String),
    #[error("`{0}` is not in lower case: every folder and tag name is (write `{1}`)")]
    NotLowercase(String, String),
    #[error("the alias `{0}`: {1}")]
    BadAlias(String, String),
    #[error("the folder `{0}` is declared twice (names are compared without case)")]
    DuplicateFolder(String),
    #[error("the folder `{folder}` names the kind `{kind}`, which is not declared")]
    UnknownKind { folder: String, kind: String },
    #[error("the folder `{folder}` uses the kind `{kind}` on two levels")]
    KindTwice { folder: String, kind: String },
    #[error("the kind `{kind}`: {problem}")]
    BadDerive { kind: String, problem: String },
    #[error("describe: {0}")]
    BadDescribe(String),
    #[error("rule {index}: {problem}")]
    BadRule { index: usize, problem: String },
    #[error("themes {index}: {problem}")]
    BadThemes { index: usize, problem: String },
    #[error("the tag `{tag}` is declared twice: {first} and {second}; one tag must mean one thing")]
    Ambiguous { tag: String, first: String, second: String },
}

impl Declaration {
    /// The aliases in force: the declared ones, else the built-in set less those whose folder is not declared.
    pub fn aliases(&self) -> Vec<crate::case::Alias> {
        if !self.aliases.is_empty() {
            return self.aliases.clone();
        }
        crate::case::default_aliases().into_iter().filter(|alias| self.folders.iter().any(|folder| folder.name == alias.folder)).collect()
    }

    /// Read and check a declaration.
    pub fn parse(text: &str) -> Result<Declaration, DeclarationError> {
        let declaration: Declaration = toml::from_str(text).map_err(|error| DeclarationError::Unparsable(error.to_string()))?;
        declaration.validate()?;
        Ok(declaration)
    }

    /// Read and check a declaration file.
    pub fn read(path: &std::path::Path) -> Result<Declaration, DeclarationError> {
        let text = std::fs::read_to_string(path).map_err(|error| DeclarationError::Unparsable(format!("{}: {error}", path.display())))?;
        Declaration::parse(&text)
    }

    /// The declaration as TOML, for a tool that changes it.
    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("a declaration always serialises")
    }

    /// Check that the declaration means one tree: names that can be folders, kinds that exist, and no tag with two
    /// meanings (in two kinds, twice in one kind, or both a folder's tag and a level's value). Names are compared
    /// without case, as the folders they become are.
    pub fn validate(&self) -> Result<(), DeclarationError> {
        if self.folders.is_empty() {
            return Err(DeclarationError::NoFolders);
        }
        for (index, themes) in self.themes.iter().enumerate() {
            let problem = |problem: String| DeclarationError::BadThemes { index: index + 1, problem };
            let Some(folder) = self.folders.iter().find(|folder| folder.name == themes.folder) else {
                return Err(problem(format!("no top folder `{}`", themes.folder)));
            };
            if !folder.levels.contains(&themes.kind) {
                return Err(problem(format!("`{}` has no level `{}`", themes.folder, themes.kind)));
            }
            if themes.max == 0 || !(0.0..=1.0).contains(&themes.least) {
                return Err(problem("`max` must be at least 1 and `least` a share from 0 to 1".to_owned()));
            }
        }
        let mut meanings: HashMap<String, String> = HashMap::new();
        let mut claim = |tag: &str, meaning: String| -> Result<(), DeclarationError> {
            check_name(tag)?;
            match meanings.insert(tag.to_lowercase(), meaning.clone()) {
                Some(first) => Err(DeclarationError::Ambiguous { tag: tag.to_owned(), first, second: meaning }),
                None => Ok(()),
            }
        };
        // A kind may have no tags yet: its level then shows no folders until it gets some.
        for (kind_name, kind) in &self.kinds {
            for tag in &kind.tags {
                claim(tag, format!("a tag of the kind `{kind_name}`"))?;
            }
        }
        for (kind_name, kind) in &self.kinds {
            let bad = |problem: &str| DeclarationError::BadDerive { kind: kind_name.clone(), problem: problem.to_owned() };
            if !kind.cameras.is_empty() && kind.derive != Some(Derive::Camera) {
                return Err(bad("`cameras` needs `derive = \"camera\"`"));
            }
            if let Some(tag) = kind.cameras.keys().find(|tag| !kind.tags.contains(tag)) {
                return Err(bad(&format!("`cameras` names `{tag}`, which is not one of its tags")));
            }
            if let Some(tag) = kind.catchall.as_ref().filter(|tag| !kind.tags.contains(tag)) {
                return Err(bad(&format!("`catchall` names `{tag}`, which is not one of its tags")));
            }
            if let Some(tag) = kind.names.keys().find(|tag| !kind.tags.contains(tag)) {
                return Err(bad(&format!("`names` names `{tag}`, which is not one of its tags")));
            }
            let mut shown: Vec<String> = Vec::new();
            for tag in &kind.tags {
                let name = kind.shown(tag);
                check_name(name)?;
                if shown.contains(&name.to_lowercase()) {
                    return Err(bad(&format!("two of its values show the folder name `{name}`")));
                }
                shown.push(name.to_lowercase());
            }
        }
        let mut folder_names: Vec<String> = Vec::new();
        for folder in &self.folders {
            check_name(&folder.name)?;
            if folder_names.contains(&folder.name.to_lowercase()) {
                return Err(DeclarationError::DuplicateFolder(folder.name.clone()));
            }
            folder_names.push(folder.name.to_lowercase());
            claim(folder.tag(), format!("the tag of the folder `{}`", folder.name))?;
            for (index, kind) in folder.levels.iter().enumerate() {
                if !self.kinds.contains_key(kind) {
                    return Err(DeclarationError::UnknownKind { folder: folder.name.clone(), kind: kind.clone() });
                }
                if folder.levels[..index].contains(kind) {
                    return Err(DeclarationError::KindTwice { folder: folder.name.clone(), kind: kind.clone() });
                }
            }
            // With `skip`, a folder lists the values of every later level side by side: their shown names must differ.
            if folder.gaps == GapMode::Skip {
                let mut side_by_side: HashMap<String, String> = HashMap::new();
                for kind in &folder.levels {
                    for tag in &self.kinds[kind].tags {
                        let name = self.kinds[kind].shown(tag).to_lowercase();
                        if let Some(first) = side_by_side.insert(name.clone(), format!("`{tag}` of the kind `{kind}`")) {
                            return Err(DeclarationError::Ambiguous { tag: name, first, second: format!("`{tag}` of the kind `{kind}`, side by side in the folder `{}`", folder.name) });
                        }
                    }
                }
            }
        }
        let declared = self.tags();
        let top: Vec<&str> = self.folders.iter().map(TopFolder::tag).collect();
        for (index, alias) in self.aliases.iter().enumerate() {
            let bad = |problem: &str| DeclarationError::BadAlias(alias.name.clone(), problem.to_owned());
            if !self.folders.iter().any(|folder| folder.name == alias.folder) {
                return Err(bad(&format!("`{}` is no top folder", alias.folder)));
            }
            if self.folders.iter().any(|folder| crate::case::same(&folder.name, &alias.name) && folder.name != alias.folder) {
                return Err(bad("it is the name of another top folder"));
            }
            if self.aliases[..index].iter().any(|earlier| crate::case::same(&earlier.name, &alias.name)) {
                return Err(bad("declared twice"));
            }
        }
        for source in &self.source_albums {
            let bad = |problem: String| DeclarationError::BadDescribe(format!("source album `{}`: {problem}", source.album));
            if let Some(category) = source.category.as_deref().filter(|category| !top.contains(category)) {
                return Err(bad(format!("`{category}` is no top folder's tag")));
            }
            if let Some(tag) = source.tags.iter().find(|tag| !declared.contains(tag)) {
                return Err(bad(format!("`{tag}` is not a declared tag")));
            }
            if source.fallback && source.category.is_none() {
                return Err(bad("a fallback needs a category: that is where its pictures go when nothing else places them".to_owned()));
            }
            if source.ours == Some(false) && source.category.as_deref().is_some_and(|category| self.ours_only(category)) {
                return Err(bad("a received picture cannot go into a folder of our own pictures only".to_owned()));
            }
        }
        for (name, profile) in &self.describe.profiles {
            let bad = |problem: String| DeclarationError::BadDescribe(format!("the profile `{name}`: {problem}"));
            let fields = profile.fields.clone().unwrap_or_default();
            if fields.values().any(|kind| *kind == FieldKind::Category) && self.describe.categories.is_empty() {
                return Err(bad("a field of kind category needs the declared categories".to_owned()));
            }
            for (field, _) in fields.iter().filter(|(_, kind)| **kind == FieldKind::Level) {
                let kind_name = field.strip_prefix(LEVEL_PREFIX).unwrap_or_default();
                match self.kinds.get(kind_name) {
                    None => return Err(bad(format!("the field `{field}` is of kind level, so it is named `{LEVEL_PREFIX}` and a declared kind"))),
                    Some(kind) if kind.catchall.is_none() => {
                        return Err(bad(format!("the field `{field}` answers from the kind `{kind_name}`, which needs a `catchall` for an answer outside its tags")))
                    }
                    Some(_) => {}
                }
            }
            for part in profile.description.iter().flat_map(|template| template.split('{').skip(1)) {
                let field = part.split('}').next().unwrap_or_default();
                if profile.fields.is_some() && !fields.contains_key(field) {
                    return Err(bad(format!("`{{{field}}}` is not one of its fields")));
                }
            }
            for part in profile.name.iter().flatten() {
                if profile.fields.is_some() && !fields.contains_key(part) && !FACT_PARTS.contains(&part.as_str()) {
                    return Err(bad(format!("the name part `{part}` is neither one of its fields nor a fact")));
                }
            }
        }
        if let Some(classifier) = &self.describe.classifier {
            let bad = |problem: String| DeclarationError::BadDescribe(format!("the classifier: {problem}"));
            if classifier.categories.len() < 2 {
                return Err(bad("it needs at least two categories".to_owned()));
            }
            if let Some(category) = classifier.categories.keys().find(|category| !top.contains(&category.as_str())) {
                return Err(bad(format!("`{category}` is no top folder's tag")));
            }
            if !(classifier.threshold > 0.0 && classifier.threshold <= 1.0) {
                return Err(bad("the threshold lies above 0 and at most 1".to_owned()));
            }
            if !(64..=1024).contains(&classifier.edge) {
                return Err(bad("the edge lies from 64 to 1024 pixels".to_owned()));
            }
        }
        for (index, rule) in self.rules.iter().enumerate() {
            let bad = |problem: String| DeclarationError::BadRule { index: index + 1, problem };
            if let Some(tag) = rule.tags.iter().find(|tag| !declared.contains(tag)) {
                return Err(bad(format!("`{tag}` is not a declared tag")));
            }
            if !rule.tags.iter().any(|tag| top.contains(&tag.as_str())) {
                return Err(bad("it gives no top folder's tag".to_owned()));
            }
            if rule.camera.is_none() && rule.name.as_deref().is_none_or(str::is_empty) && rule.prefix.as_deref().is_none_or(str::is_empty) {
                return Err(bad("it has no condition (`camera`, `prefix` or `name`)".to_owned()));
            }
        }
        Ok(())
    }

    /// Every tag the declaration names, folders' tags first, each once.
    pub fn tags(&self) -> Vec<String> {
        let folders = self.folders.iter().map(|folder| folder.tag().to_owned());
        let kinds = self.kinds.values().flat_map(|kind| kind.tags.iter().cloned());
        folders.chain(kinds).collect()
    }

    /// The declaration with the tag `old` named `new` wherever it is declared: a kind's value, or a top folder's tag
    /// (the folder keeps its name).
    pub fn renamed(&self, old: &str, new: &str) -> Declaration {
        let mut renamed = self.clone();
        for kind in renamed.kinds.values_mut() {
            for tag in kind.tags.iter_mut().filter(|tag| *tag == old) {
                *tag = new.to_owned();
            }
            if let Some(name) = kind.names.remove(old) {
                kind.names.insert(new.to_owned(), name);
            }
            if kind.catchall.as_deref() == Some(old) {
                kind.catchall = Some(new.to_owned());
            }
        }
        for folder in renamed.folders.iter_mut().filter(|folder| folder.tag() == old) {
            folder.tag = Some(new.to_owned());
        }
        renamed
    }

    /// The catch-all values: each with the name of its kind.
    pub fn catchalls(&self) -> BTreeMap<&str, &str> {
        self.kinds.iter().filter_map(|(name, kind)| kind.catchall.as_deref().map(|tag| (tag, name.as_str()))).collect()
    }

    /// The kind a tag belongs to, if it is a level's value.
    pub fn kind_of(&self, tag: &str) -> Option<&str> {
        self.kinds.iter().find(|(_, kind)| kind.tags.iter().any(|value| value == tag)).map(|(name, _)| name.as_str())
    }

    /// The name the folder of a level's value shows: its declared name, else the tag (also for a tag that is no
    /// level's value).
    pub fn shown_name<'a>(&'a self, tag: &'a str) -> &'a str {
        self.kinds.values().find(|kind| kind.tags.iter().any(|value| value == tag)).map_or(tag, |kind| kind.shown(tag))
    }

    /// The skeleton: every folder the declaration makes, indented by depth, the kind of each level in brackets.
    pub fn skeleton(&self) -> String {
        let mut out = String::new();
        for folder in &self.folders {
            out.push_str(&format!(
                "{}/  (tag {}; gaps {}; delete {}; duplicates {})\n",
                folder.name,
                folder.tag(),
                match folder.gaps {
                    GapMode::Strict => "strict",
                    GapMode::Skip => "skip",
                },
                match folder.delete {
                    DeleteMode::Picture => "picture",
                    DeleteMode::Tag => "tag",
                },
                match folder.duplicates {
                    DuplicateMode::Add => "add",
                    DuplicateMode::Refuse => "refuse",
                }
            ));
            self.skeleton_levels(folder, None, 1, &mut out);
        }
        out
    }

    fn skeleton_levels(&self, folder: &TopFolder, after: Option<usize>, depth: usize, out: &mut String) {
        for level in folder.next_levels(after) {
            let kind = &folder.levels[level];
            for tag in &self.kinds[kind].tags {
                let shown = self.kinds[kind].shown(tag);
                let said = if shown == tag { String::new() } else { format!(" (tag {tag})") };
                out.push_str(&format!("{}{shown}/  [{kind}]{said}\n", "  ".repeat(depth)));
                self.skeleton_levels(folder, Some(level), depth + 1, out);
            }
        }
    }
}

fn check_name(name: &str) -> Result<(), DeclarationError> {
    let bad = name.trim() != name || name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0');
    if bad {
        return Err(DeclarationError::BadName(name.to_owned()));
    }
    let lowered = crate::case::lower(name);
    if lowered != name {
        return Err(DeclarationError::NotLowercase(name.to_owned(), lowered));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../tests/example.toml");

    #[test]
    fn the_example_reads_with_its_defaults() {
        let declaration = Declaration::parse(EXAMPLE).unwrap();
        assert_eq!(declaration.folders.len(), 4);
        assert_eq!(declaration.folders[0].delete, DeleteMode::Tag);
        assert_eq!(declaration.folders[0].duplicates, DuplicateMode::Refuse);
        assert_eq!(declaration.folders[1].delete, DeleteMode::Picture);
        assert_eq!(declaration.folders[1].duplicates, DuplicateMode::Add);
        assert_eq!(declaration.folders[1].tag(), "photos");
        assert_eq!((declaration.folders[0].gaps, declaration.folders[1].gaps, declaration.folders[2].gaps), (GapMode::Strict, GapMode::Skip, GapMode::Strict));
        assert_eq!(declaration.kind_of("2026"), Some("year"));
        assert_eq!(
            declaration.tags(),
            ["screenshots", "photos", "wallpaper", "ephemera", "laptop", "desktop", "01", "02", "concert", "wedding", "family", "travel", "2025", "2026"]
        );
    }

    #[test]
    fn a_renamed_tag_is_renamed_wherever_it_is_declared() {
        let declaration = Declaration::parse(EXAMPLE).unwrap();
        let renamed = declaration.renamed("laptop", "notebook").renamed("photos", "pictures");
        assert_eq!(renamed.kinds["device"].tags, ["notebook", "desktop"]);
        assert_eq!((renamed.folders[1].name.as_str(), renamed.folders[1].tag()), ("photos", "pictures"));
        assert!(renamed.validate().is_ok());
    }

    #[test]
    fn derivations_cameras_and_rules_are_checked() {
        let base = "[kinds.device]\ntags = [\"phone\"]\nderive = \"camera\"\ncameras = { phone = [\"Pixel\"] }\n[[folders]]\nname = \"shots\"\nlevels = [\"device\"]\ncomplete = true\n";
        let good = Declaration::parse(&format!("{base}[[rules]]\ntags = [\"shots\"]\nname = \"screenshot\"\n")).unwrap();
        assert!(good.folders[0].complete);
        assert_eq!(Declaration::parse(&good.to_toml()).unwrap(), good);
        assert!(matches!(refused(&base.replace("phone = [", "tablet = [")), DeclarationError::BadDerive { .. }));
        assert!(matches!(refused(&base.replace("derive = \"camera\"\n", "")), DeclarationError::BadDerive { .. }));
        assert!(matches!(refused(&format!("{base}[[rules]]\ntags = [\"phone\"]\nname = \"x\"\n")), DeclarationError::BadRule { .. }));
        assert!(matches!(refused(&format!("{base}[[rules]]\ntags = [\"shots\"]\n")), DeclarationError::BadRule { .. }));
    }

    #[test]
    fn describing_has_defaults_and_declared_profiles() {
        let plain = Declaration::parse(EXAMPLE).unwrap();
        assert_eq!((plain.describe.language.as_str(), plain.describe.neurons_per_day), ("English", 2000));
        assert_eq!(plain.describe.profile("screenshots"), Profile::default(), "the built-in default");
        let text = format!(
            "{EXAMPLE}\n[describe]\ncategories = [\"document\", \"photo\"]\n[describe.profiles.screenshots]\nmodel = false\n\
             [describe.profiles.default]\nfields = {{ caption = \"text\", kind = \"category\" }}\ndescription = \"{{caption}}\"\nname = [[\"city\"], [\"kind\"]]\n"
        );
        let declared = Declaration::parse(&text).unwrap();
        assert!(!declared.describe.profile("screenshots").model);
        assert_eq!(declared.describe.profile("photos").fields.unwrap()["kind"], FieldKind::Category);
        let wrong = text.replace("[\"kind\"]]", "[\"place\"]]");
        assert!(matches!(Declaration::parse(&wrong), Err(DeclarationError::BadDescribe(_))));
    }

    #[test]
    fn a_classifier_chooses_among_top_folders_only() {
        let text = format!(
            "{EXAMPLE}\n[describe.classifier]\nthreshold = 0.6\n[describe.classifier.categories]\nphotos = \"a photo\"\nscreenshots = \"a capture of a screen\"\n"
        );
        let declared = Declaration::parse(&text).unwrap();
        let classifier = declared.describe.classifier.unwrap();
        assert_eq!((classifier.threshold, classifier.edge, classifier.question.as_str()), (0.6, 384, "Which kind of picture is this?"));
        assert!(Declaration::parse(EXAMPLE).unwrap().describe.classifier.is_none(), "none unless declared");
        for wrong in [text.replace("photos = ", "posters = "), text.replace("0.6", "1.5"), text.replace("screenshots = \"a capture of a screen\"\n", "")] {
            assert!(matches!(Declaration::parse(&wrong), Err(DeclarationError::BadDescribe(_))), "{wrong}");
        }
    }

    #[test]
    fn it_survives_being_written_and_read_again() {
        let declaration = Declaration::parse(EXAMPLE).unwrap();
        assert_eq!(Declaration::parse(&declaration.to_toml()).unwrap(), declaration);
    }

    #[test]
    fn the_skeleton_lists_every_declared_folder_in_order() {
        let skeleton = Declaration::parse(EXAMPLE).unwrap().skeleton();
        let lines: Vec<&str> = skeleton.lines().map(str::trim_end).collect();
        assert_eq!(
            lines,
            [
                "screenshots/  (tag screenshots; gaps strict; delete tag; duplicates refuse)",
                "  laptop/  [device]",
                "    2025/  [year]",
                "      01/  [month]",
                "      02/  [month]",
                "    2026/  [year]",
                "      01/  [month]",
                "      02/  [month]",
                "  desktop/  [device]",
                "    2025/  [year]",
                "      01/  [month]",
                "      02/  [month]",
                "    2026/  [year]",
                "      01/  [month]",
                "      02/  [month]",
                "photos/  (tag photos; gaps skip; delete picture; duplicates add)",
                "  family/  [theme]",
                "    2025/  [year]",
                "    2026/  [year]",
                "  travel/  [theme]",
                "    2025/  [year]",
                "    2026/  [year]",
                "  2025/  [year]",
                "  2026/  [year]",
                "wallpapers/  (tag wallpaper; gaps strict; delete picture; duplicates add)",
                "ephemera/  (tag ephemera; gaps strict; delete picture; duplicates add)",
                "  2025/  [year]",
                "    concert/  [occasion]",
                "    wedding/  [occasion]",
                "  2026/  [year]",
                "    concert/  [occasion]",
                "    wedding/  [occasion]",
            ]
        );
    }

    fn refused(text: &str) -> DeclarationError {
        Declaration::parse(text).unwrap_err()
    }

    #[test]
    fn a_tag_in_two_kinds_is_refused() {
        let text = "[kinds.a]\ntags = [\"x\"]\n[kinds.b]\ntags = [\"x\"]\n[[folders]]\nname = \"f\"\n";
        assert!(matches!(refused(text), DeclarationError::Ambiguous { tag, .. } if tag == "x"));
        let twin = "[kinds.a]\ntags = [\"x\"]\n[kinds.b]\ntags = [\"X\"]\n[[folders]]\nname = \"f\"\n";
        assert!(matches!(refused(twin), DeclarationError::NotLowercase(tag, lowered) if tag == "X" && lowered == "x"));
    }

    const SHOWN: &str = "[kinds.theme]\ntags = [\"food\", \"other_theme\"]\ncatchall = \"other_theme\"\n[kinds.theme.names]\nother_theme = \"other\"\n\
[kinds.occasion]\ntags = [\"dining\", \"other_occasion\"]\ncatchall = \"other_occasion\"\n[kinds.occasion.names]\ndining = \"food\"\nother_occasion = \"other\"\n\
[[folders]]\nname = \"photos\"\nlevels = [\"theme\"]\n[[folders]]\nname = \"ephemera\"\nlevels = [\"occasion\"]\n";

    #[test]
    fn a_value_shows_a_name_of_its_own_while_its_tag_stays_one_thing() {
        let declaration = Declaration::parse(SHOWN).unwrap();
        assert_eq!(declaration.shown_name("other_theme"), "other");
        assert_eq!(declaration.shown_name("other_occasion"), "other", "two kinds may show one name");
        assert_eq!(declaration.shown_name("dining"), "food");
        assert_eq!(declaration.shown_name("food"), "food", "a value without a name of its own shows its tag");
        assert_eq!(declaration.shown_name("photos"), "photos", "no value, no change");
        assert_eq!(declaration.kinds["occasion"].tag_shown_as("FOOD"), Some("dining"));
        assert_eq!(declaration.kinds["theme"].tag_shown_as("dining"), None);
        assert!(declaration.skeleton().contains("  other/  [theme] (tag other_theme)"));
        assert_eq!(Declaration::parse(&declaration.to_toml()).unwrap(), declaration, "the names survive a write");
        let renamed = declaration.renamed("other_theme", "misc_theme");
        assert_eq!(renamed.shown_name("misc_theme"), "other");
        assert_eq!(renamed.kinds["theme"].catchall.as_deref(), Some("misc_theme"));
        // The tag of one kind is still no tag of another, whatever the folders show.
        assert!(matches!(refused(&SHOWN.replace("dining", "food")), DeclarationError::Ambiguous { .. }));
    }

    #[test]
    fn shown_names_that_clash_or_name_nothing_are_refused() {
        let refusal = |text: &str| refused(text).to_string();
        assert!(refusal(&SHOWN.replace("other_theme = \"other\"", "nothing = \"other\"")).contains("`nothing`, which is not one of its tags"));
        assert!(refusal(&SHOWN.replace("other_theme = \"other\"", "other_theme = \"food\"")).contains("show the folder name `food`"), "two values of one kind");
        assert!(matches!(refused(&SHOWN.replace("other_theme = \"other\"", "other_theme = \"Other\"")), DeclarationError::NotLowercase(..)));
        // A folder that lists several kinds side by side cannot show one name twice.
        let side_by_side = SHOWN.replace("name = \"ephemera\"\nlevels = [\"occasion\"]", "name = \"ephemera\"\nlevels = [\"occasion\", \"theme\"]\ngaps = \"skip\"");
        assert!(matches!(refused(&side_by_side), DeclarationError::Ambiguous { .. }));
    }

    #[test]
    fn a_skip_layout_whose_kinds_could_meet_by_name_in_one_folder_is_refused() {
        // With `skip`, a folder lists the values of every later kind side by side, so two kinds must not share a name.
        let text = "[kinds.a]\ntags = [\"x\"]\n[kinds.b]\ntags = [\"x\"]\n[[folders]]\nname = \"f\"\nlevels = [\"a\", \"b\"]\ngaps = \"skip\"\n";
        assert!(matches!(refused(text), DeclarationError::Ambiguous { tag, .. } if tag == "x"));
    }

    #[test]
    fn a_folder_tag_that_is_also_a_level_value_is_refused() {
        let text = "[kinds.a]\ntags = [\"photos\"]\n[[folders]]\nname = \"photos\"\n";
        assert!(matches!(refused(text), DeclarationError::Ambiguous { .. }));
    }

    #[test]
    fn mistakes_in_folders_are_refused() {
        assert_eq!(refused("folders = []"), DeclarationError::NoFolders);
        assert!(matches!(refused("[[folders]]\nname = \"a/b\"\n"), DeclarationError::BadName(_)));
        assert!(matches!(refused("[[folders]]\nname = \"a\"\n[[folders]]\nname = \"A\"\ntag = \"other\"\n"), DeclarationError::NotLowercase(..)));
        assert!(matches!(refused("[[folders]]\nname = \"a\"\n[[folders]]\nname = \"a\"\ntag = \"other\"\n"), DeclarationError::DuplicateFolder(_)));
        assert!(matches!(refused("[[folders]]\nname = \"a\"\n[[aliases]]\nname = \"Pics\"\nfolder = \"b\"\n"), DeclarationError::BadAlias(..)));
        assert!(matches!(refused("[[folders]]\nname = \"a\"\n[[folders]]\nname = \"b\"\n[[aliases]]\nname = \"A\"\nfolder = \"b\"\n"), DeclarationError::BadAlias(..)));
        let aliased = Declaration::parse("[[folders]]\nname = \"a\"\n[[aliases]]\nname = \"Camera Roll\"\nfolder = \"a\"\n").unwrap();
        assert_eq!(aliased.aliases().len(), 1, "declared aliases replace the built-in set");
        let plain = Declaration::parse("[[folders]]\nname = \"photos\"\n").unwrap();
        assert_eq!(plain.aliases().iter().map(|alias| alias.name.as_str()).collect::<Vec<_>>(), ["Camera Roll", "Camera"], "built-in aliases to undeclared folders drop out");
        assert!(matches!(refused("[[folders]]\nname = \"a\"\nlevels = [\"none\"]\n"), DeclarationError::UnknownKind { .. }));
        assert!(matches!(
            refused("[kinds.k]\ntags = [\"v\"]\n[[folders]]\nname = \"a\"\nlevels = [\"k\", \"k\"]\n"),
            DeclarationError::KindTwice { .. }
        ));
        assert!(Declaration::parse("[kinds.k]\ntags = []\n[[folders]]\nname = \"a\"\nlevels = [\"k\"]\n").is_ok(), "a kind may be empty for now");
        assert!(matches!(refused("[[folders]]\nname = \"a\"\ncolour = \"red\"\n"), DeclarationError::Unparsable(_)));
        assert!(matches!(refused("[[folders]]\nname = \"a\"\ndelete = \"purge\"\n"), DeclarationError::Unparsable(_)));
    }

    #[test]
    fn media_defaults_to_images_and_a_declaration_may_be_for_videos() {
        let images = Declaration::parse("[[folders]]\nname = \"photos\"\n").unwrap();
        assert_eq!(images.media, Media::Image);
        assert!(!images.to_toml().contains("media"), "the default is not written");
        let videos = Declaration::parse("media = \"video\"\n[[folders]]\nname = \"clips\"\n").unwrap();
        assert_eq!((videos.media, videos.media.kind()), (Media::Video, immich_api::AssetKind::Video));
        assert!(Declaration::parse("media = \"audio\"\n[[folders]]\nname = \"clips\"\n").is_err());
        assert_eq!(Declaration::parse(&videos.to_toml()).unwrap(), videos);
    }

    #[test]
    fn the_new_picture_rules_are_checked() {
        let refused = |text: &str| Declaration::parse(text).unwrap_err().to_string();
        let kinds = "[kinds.theme]\ntags = [\"records\", \"other\"]\n";
        let folder = "[[folders]]\nname = \"photos\"\nlevels = [\"theme\"]\n";
        let ok = Declaration::parse(&format!("{kinds}catchall = \"other\"\n{folder}")).unwrap();
        assert_eq!(ok.catchalls().get("other"), Some(&"theme"));
        assert!(refused(&format!("{kinds}catchall = \"misc\"\n{folder}")).contains("not one of its tags"), "a catch-all is one of the kind's tags");
        assert!(refused(&format!("{kinds}{folder}[[source_albums]]\nalbum = \"Saved\"\nfallback = true\n")).contains("needs a category"));
        let level = |kind: &str| format!("{kinds}{kind}{folder}[describe.profiles.photos]\nfields = {{ caption = \"text\", level_theme = \"level\" }}\n");
        assert!(refused(&level("")).contains("needs a `catchall`"), "a closed list needs the catch-all an outside answer becomes");
        assert!(Declaration::parse(&level("catchall = \"other\"\n")).is_ok());
        assert!(refused(&format!("{kinds}catchall = \"other\"\n{folder}[describe.profiles.photos]\nfields = {{ theme = \"level\" }}\n")).contains("level_"));
        // A rule may go by a file name's start alone, and says whether it is ours or soft.
        let rules = format!("{kinds}{folder}[[rules]]\ntags = [\"photos\"]\nprefix = \"cam_\"\nours = true\nsoft = true\n");
        let parsed = Declaration::parse(&rules).unwrap();
        assert!(parsed.rules[0].ours && parsed.rules[0].soft);
    }
}
