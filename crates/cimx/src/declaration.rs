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
    /// The kinds of tag, by name, each with its tags in the order their folders are listed.
    #[serde(default)]
    pub kinds: BTreeMap<String, Kind>,
    /// The folders at the root, in order.
    pub folders: Vec<TopFolder>,
}

/// A kind of tag: the values one level of a layout can take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kind {
    pub tags: Vec<String>,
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
    #[error("the folder `{0}` is declared twice (names are compared without case)")]
    DuplicateFolder(String),
    #[error("the folder `{folder}` names the kind `{kind}`, which is not declared")]
    UnknownKind { folder: String, kind: String },
    #[error("the folder `{folder}` uses the kind `{kind}` on two levels")]
    KindTwice { folder: String, kind: String },
    #[error("the tag `{tag}` is declared twice: {first} and {second}; one tag must mean one thing")]
    Ambiguous { tag: String, first: String, second: String },
}

impl Declaration {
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
        }
        for folder in renamed.folders.iter_mut().filter(|folder| folder.tag() == old) {
            folder.tag = Some(new.to_owned());
        }
        renamed
    }

    /// The kind a tag belongs to, if it is a level's value.
    pub fn kind_of(&self, tag: &str) -> Option<&str> {
        self.kinds.iter().find(|(_, kind)| kind.tags.iter().any(|value| value == tag)).map(|(name, _)| name.as_str())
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
                out.push_str(&format!("{}{tag}/  [{kind}]\n", "  ".repeat(depth)));
                self.skeleton_levels(folder, Some(level), depth + 1, out);
            }
        }
    }
}

fn check_name(name: &str) -> Result<(), DeclarationError> {
    let bad = name.trim() != name || name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0');
    if bad {
        Err(DeclarationError::BadName(name.to_owned()))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../tests/example.toml");

    #[test]
    fn the_example_reads_with_its_defaults() {
        let declaration = Declaration::parse(EXAMPLE).unwrap();
        assert_eq!(declaration.folders.len(), 3);
        assert_eq!(declaration.folders[0].delete, DeleteMode::Tag);
        assert_eq!(declaration.folders[0].duplicates, DuplicateMode::Refuse);
        assert_eq!(declaration.folders[1].delete, DeleteMode::Picture);
        assert_eq!(declaration.folders[1].duplicates, DuplicateMode::Add);
        assert_eq!(declaration.folders[1].tag(), "photos");
        assert_eq!((declaration.folders[0].gaps, declaration.folders[1].gaps, declaration.folders[2].gaps), (GapMode::Strict, GapMode::Skip, GapMode::Strict));
        assert_eq!(declaration.kind_of("2026"), Some("year"));
        assert_eq!(
            declaration.tags(),
            ["screenshots", "photos", "wallpaper", "laptop", "desktop", "01", "02", "family", "travel", "2025", "2026"]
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
            ]
        );
    }

    fn refused(text: &str) -> DeclarationError {
        Declaration::parse(text).unwrap_err()
    }

    #[test]
    fn a_tag_in_two_kinds_is_refused() {
        let text = "[kinds.a]\ntags = [\"x\"]\n[kinds.b]\ntags = [\"X\"]\n[[folders]]\nname = \"f\"\n";
        assert!(matches!(refused(text), DeclarationError::Ambiguous { tag, .. } if tag == "X"));
    }

    #[test]
    fn a_skip_layout_whose_kinds_could_meet_by_name_in_one_folder_is_refused() {
        // With `skip`, a folder lists the values of every later kind side by side, so two kinds must not share a name.
        let text = "[kinds.a]\ntags = [\"x\"]\n[kinds.b]\ntags = [\"X\"]\n[[folders]]\nname = \"f\"\nlevels = [\"a\", \"b\"]\ngaps = \"skip\"\n";
        assert!(matches!(refused(text), DeclarationError::Ambiguous { tag, .. } if tag == "X"));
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
        assert!(matches!(refused("[[folders]]\nname = \"a\"\n[[folders]]\nname = \"A\"\ntag = \"other\"\n"), DeclarationError::DuplicateFolder(_)));
        assert!(matches!(refused("[[folders]]\nname = \"a\"\nlevels = [\"none\"]\n"), DeclarationError::UnknownKind { .. }));
        assert!(matches!(
            refused("[kinds.k]\ntags = [\"v\"]\n[[folders]]\nname = \"a\"\nlevels = [\"k\", \"k\"]\n"),
            DeclarationError::KindTwice { .. }
        ));
        assert!(Declaration::parse("[kinds.k]\ntags = []\n[[folders]]\nname = \"a\"\nlevels = [\"k\"]\n").is_ok(), "a kind may be empty for now");
        assert!(matches!(refused("[[folders]]\nname = \"a\"\ncolour = \"red\"\n"), DeclarationError::Unparsable(_)));
        assert!(matches!(refused("[[folders]]\nname = \"a\"\ndelete = \"purge\"\n"), DeclarationError::Unparsable(_)));
    }
}
