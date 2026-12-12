<img src="apple/App/Assets.xcassets/AppIcon.appiconset/icon_128x128@2x.png" alt="" width="116" align="right">
<img src="packaging/icons/dev.hviid.ImmichMount.svg" alt="" width="108" align="right">

# Immich Mount

**Your [Immich](https://immich.app) photos and videos as a drive in Files (Nautilus), Dolphin and Finder.**

For **Linux**, on GNOME and KDE Plasma, and **macOS** 14 or later, on Apple silicon and Intel.

Immich Mount puts a self-hosted Immich library in your file manager and in every file open and upload dialog, as a
drive called **Immich Mount** (on Linux also Immich Drive or Immich, as you choose in Settings), much like a network
drive. Attach your holiday photos to an email, open a video in your editor, or drag new pictures in to upload them,
without downloading the library first.

> Immich Mount is an independent, unofficial project. It is not affiliated with, endorsed by, or sponsored by the
> Immich project or FUTO. "Immich" is used only to describe the server this software works with, and remains the
> mark of its owner.

![An Immich album in GNOME Files, with thumbnails from the server](docs/screenshots/files-album.png)

## cimx

This repository is **cimx**, a fork of [Immich Mount](https://github.com/jakobhviid/immich-mount) at v2.38.1. It
adds a folder tree made of tags: a declaration lists the folders at the root and, for each, which kind of tag forms
each level below it. The drive shows the library in that tree, and the `cimx` command checks the declaration,
creates its tags and lists the pictures and albums whose tags keep them out of the tree. Apart from this section,
this README is Immich Mount's own and describes Immich Mount.

### What is whose

| Part | From | Licence |
|---|---|---|
| `crates/cimx/` | cimx | LGPL-3.0-only WITH LGPL-3.0-linking-exception ([LICENSE.md](LICENSE.md)) |
| `LICENSE.md`, `LICENSES/`, `REUSE.toml`, `.leak-allow`, `.ci/`, `.forgejo/` | cimx | LGPL-3.0-only WITH LGPL-3.0-linking-exception |
| Everything else, with the small changes cimx makes there (the tree's extension hook, the `layout.file` setting, the workspace's default members) | Immich Mount | MIT ([LICENSE](LICENSE)) |

Upstream's licence, notices and credits are kept as they came. Per-file declarations are in [REUSE.toml](REUSE.toml).

### The declaration

A TOML file. Tags are plain labels, never paths. A top folder stands for one tag (its name, or `tag`); `levels`
names the kind of tag of each level below it, from the top down. Every declared value shows as a folder, even when
empty. `duplicates` (`add`, the default, or `refuse`) says what putting in a file the library already holds does
there; `delete` (`picture`, the default, or `tag`) says what deleting a file there does.

```toml
[kinds.device]
tags = ["laptop", "desktop"]

[kinds.year]
tags = ["2025", "2026"]

[kinds.theme]
tags = ["family", "travel"]

[[folders]]
name = "screenshots"
levels = ["device", "year"]   # screenshots/laptop/2026/
delete = "tag"
duplicates = "refuse"

[[folders]]
name = "photos"
levels = ["theme", "year"]    # photos/travel/2026/, photos/travel/, photos/2026/, then albums
gaps = "skip"
```

How tags become the tree:

- A picture shows in each top folder whose tag it carries, at every combination of its values of the levels, and
  stays at the level where its tags end.
- A picture whose tags skip a level (a year without a device, above): with `gaps = "strict"` (the default) it is
  not placed, the tags are at fault and `cimx hunt` lists it; with `gaps = "skip"` the level is passed over and it
  shows under the next level it has. With `skip`, a folder lists the values of every later level (a theme folder
  and a year folder side by side), and a year folder there holds the pictures of that year without any theme. A
  picture shows once per top folder, at the deepest folder it fits, never also above it.
- An album shows as a subfolder where all its tagged pictures meet: in every top folder whose tag they all carry, at
  the deepest folder whose tags they all carry. Pictures without any top folder's tag do not count for that. Inside
  the album folder are all its pictures; elsewhere in that top folder they do not show. An album whose pictures
  share no top folder shows nowhere.
- A declared tag folder keeps its name; anything else of the same name in that folder is marked with an underscore
  and letters before the extension, from the second on (`beach.jpg`, `beach_b.jpg`, `beach_c.jpg`, after `_z` comes
  `_ba`; a folder `trip_b`). No digit, no space: numbers in names are left for other meanings. Files are named by
  their original names.
- A stack shows as one folder where its lead would show (inside an album folder too), named after the lead's file
  name without its number and extension (`lake_mountains_1.jpg` leads the folder `lake_mountains`; a name without
  the lead's `_1` stays whole). Inside are the stack's members that folder shows, the lead first, by their own
  numbered names; they do not show beside it. A member whose tags put it elsewhere shows there as a plain picture.
  With the lead not shown (in the trash), the first member shown takes its place and the folder keeps the lead's
  name. A stack folder clashing with a file or an album folder of the same name is marked as above. The tree tells
  stack and album folders apart by their keys, never by a name.
- A declaration that gives one tag two meanings (two kinds, or a folder's tag and a level's value; names compared
  without case) is refused. So with `skip`, values of different kinds never meet by name in one folder.

### The keeper: tags for what the tree cannot place yet

`cimx keep` reads the whole library and adds tags (it never deletes; the only tags it takes off are a kind's
catch-all value when a specific value of that level is there, and, with the helper's `--case`, below, case twins):

- a picture in a declared source album (a phone's system album: its camera roll, its screenshots, a messenger's
  album) gets what that album signals, first and whatever the file's metadata says: a category (a top folder's tag)
  and level values, or, for a received picture without a category (`ours = false`), nothing: the classifier decides.
  Source albums are never shown as album folders and never listed by the hunt;
- a picture without any top folder's tag that is in a placed album gets that album's place tags (a picture added to an
  album in the app);
- otherwise the first matching `[[rules]]` entry gives it its first tags, and failing that a category the free
  `[[describe.classify]]` rules settle, when it is a top folder (`ephemera` for a camera-less `flyer`), becomes its tag;
- a rule (`[[rules]]` or `[[describe.classify]]`) declared `ours = true` says that a picture it matches is ours,
  whatever album an app saved it into: it is never "received", so `ours_only` folders take it. A rule declared
  `soft = true` is the last word only when the classifier is not sure (with a classifier at work, the picture waits
  for its answer; a sure answer overrules the rule). A source album declared `fallback = true` (it needs a
  `category`) says something only when nothing else does: no rule and no classifier answer places the picture, and a
  picture still waiting for the classifier is not given its fallback yet;
- in a top folder declared `complete = true`, a missing level's value is read from the picture itself where its kind
  says how (`derive = "year"`, `"month"`, or `"camera"` with a `cameras` table), level by level in order; a level it
  cannot read ends it, and `cimx hunt` lists the picture as `incomplete`. A kind may declare a `catchall` (one of its
  tags): a level nothing can fill gets it last, so no level holds a picture back, and the keeper takes it off again
  when a specific value of that level arrives (it is never sticky);
- a profile field of kind `level` named `level_<kind>` answers from the kind's values, a closed list the question
  states: the answer becomes the picture's value of that level, and an answer outside the list becomes the kind's
  catch-all;
- a tag means one thing in a declaration, but a folder name only has to differ from its siblings. A kind's `names`
  table (`[kinds.theme.names]`, `other_theme = "other"`) gives a value's folder the name it shows when that is not the
  tag, so two kinds can both show `other`, or one shows `food` for the tag `dining` while another has the tag `food`.
  Closed lists, the tree and the folder names a person types use the shown names; tags, keys and the keeper use the
  tags. A value with a name of its own is renamed in the declaration, not by renaming its folder.

```toml
[kinds.device]
tags = ["phone", "laptop"]
derive = "camera"
cameras = { phone = ["Pixel 8"] }   # make and model, contained, case ignored

[kinds.year]
tags = ["2025", "2026"]
derive = "year"

[[folders]]
name = "screenshots"
levels = ["device", "year"]
complete = true

[[rules]]
tags = ["screenshots"]
name = "screenshot"                 # the original file name contains it

[[rules]]
tags = ["photos"]
camera = true                       # its metadata names a camera

[[source_albums]]
album = "Captured by Me"            # the album's name, matched without case
category = "photos"

[[source_albums]]
album = "Screenshots"
category = "screenshots"
tags = ["phone"]                    # the device, a level value

[[source_albums]]
album = "Recently Saved"
ours = false                        # received: no metadata rule applies, the classifier decides
```

`cimx keep` runs one pass and prints what it did and what is left: the tags it adds and the catch-alls it takes off, the
pictures that show in each top folder, and `unplaced`, the pictures no folder shows. With `--dry-run` it writes nothing;
with `--classified DIR` (the classifier's state folder) the kept verdicts count and a picture the classifier has not
answered yet waits, and without it nothing waits, so the dry run shows what the soft rules, the fallbacks and the
catch-alls place by themselves (`waiting_for_classifier` counts the pictures a classifier would be asked about).

A declaration shows one kind of media: images (the default) or, with `media = "video"`, videos. A tree of images never
holds a video, and a tree of videos never holds an image; the hidden video half of a Live Photo belongs to its picture
and is never shown as a video. A second tree for the other media is a second declaration file, mounted by a second
instance of the drive. `cimx keep` takes several declarations (`-d images.toml -d videos.toml`, or `CIMX_DECLARATION`
with the paths separated by `:`): one keeper serves them with one state folder and one daily ceiling (the declarations
must declare the same `neurons_per_day`). `cimx keep --serve` is the helper next to the
Gallery: started by systemd on its socket (or `--listen ADDR`), it answers every HTTP request with `202` at once and
runs a pass (requests during a pass make one more after it), and ends after `--idle` seconds (60) without one; `--idle 0` keeps it running, for a place that cannot start it on demand.
With `--describe DIR` (the describing state folder, the hosted model's credential in the environment) each keeper
pass is followed by a describing pass: when the day's meter has room, every waiting picture, newest first, the
classifier first for what the free steps do not settle, until the day's ceiling; a picture whose preview the Gallery
has not made yet waits for a later pass. There is no timer: the helper is woken by the Gallery's events only, so a day
without any event leaves the backlog waiting until the next one (a one-off request to the socket starts a pass).
With `--case` each pass first does what `cimx case --apply` does for the names that came in upper case since (a
phone's album sync creating `Screenshots` beside `screenshots`, see "Names are lower case"), on the same event and
with no timer of its own.
`cimx apply --keeper URL [--apply]` declares the Gallery's own workflows that wake it: one webhook step on
`AssetCreate` and one on `AssetMetadataExtraction` (when the picture's date and camera are known), named
`cimx keeper (<trigger>)`.

### Stacks and descriptions

`cimx stack` lists the stacks its rules would make, and `--apply` makes them (the primary first): bursts (the same
camera model, at most 2 s apart), series (2 to 10 s, the second among the three the Gallery finds most like the
first), camera-less series (the same name family, under 10 s, similar), and the Gallery's own duplicate groups.
Videos, pictures already stacked, and pictures whose albums or top folder tags differ never stack. A favourite
leads, else the earliest taken.

`cimx describe --state DIR` describes pictures with a vision model, newest first and one per stack, within a daily
ceiling of the provider's units (Neurons). A dry run lists what it would send and the estimate of each;
`--preview` calls the model under the meter and writes nothing to the Gallery (descriptions, name parts and names
are printed); `--apply` also writes them. Each call first reserves its
worst case in the day's ledger in `DIR` under a file lock, so no two runs together pass the ceiling; the provider's
reported units then replace the reservation. An answer that runs to its cap, is not JSON or breaks the schema is
retried once in plain JSON mode. The caption and its keywords go into the picture's description (and its stack
members'), but only over an empty description, a camera or app placeholder, or the text this machinery wrote last; a
person's text is never replaced. The whole record goes into the picture's key-value metadata under `cimx.describe`.

`cimx describe --levels` is the pass for pictures described before a level was declared: it asks only for the level
values such a picture still lacks (no value of the kind but its catch-all), from the closed lists, with a short question
and a few tokens of answer, so a call costs a fraction of a description. It uses the same meter, ceiling and endpoints;
it writes only the level tags, leaves the picture's description and record alone, and keeps its own ledger
(`levels.json` in `DIR`): a picture answered for is not asked again, whatever the answer was. The keeper runs it after
each describing pass, while the day's meter has room. A dry run lists the pictures waiting and the estimate of each.

Two seams are declared data, so the order of classifying and describing can change without code: a picture's
category is an input (the owner's own top folder tag; else the tag the keeper's free steps give it, from a source
album, an album of the owner's or a declared free rule on its metadata; else the declared classifier's sure answer)
and can be an output (a field of kind `category`, answered from the closed list `categories`). The category's profile says
whether its pictures reach the paid model at all, and gives the prompt, the answer's fields and the templates of the
description and of a name. A category without a profile uses `default`; an undeclared `default` is the built-in one
(prompt p1, fields caption, setting, subject, keywords, medium and people).

```toml
[describe]
language = "English"                         # of captions and keywords
neurons_per_day = 2000
categories = ["document", "chat", "other"]   # what a field of kind "category" may answer

[describe.profiles.screenshots]              # pictures that come with the category "screenshots"
prompt = "Say in {language} what this screen shows, as JSON."
fields = { app = "word", kind = "category", summary = "text" }   # text, word, words, phrases, count, category
description = "{summary}"
name = [["source"], ["partner", "content"]]  # slots of parts: each the first part that is known
text_only_from = 40                          # with this much read text, the picture itself is not sent
max_tokens = 150

[describe.profiles.unknown]
model = false                                # never sent to the paid model

[[describe.classify]]                        # free rules, after the owner's tag, before the classifier
category = "photos"
camera = true

[describe.classifier]                        # for pictures no free step settles
question = "Which kind of picture is this?"
threshold = 0.5                              # below it the picture is not guessed: it waits
edge = 384                                   # the long edge of the picture sent
[describe.classifier.categories]             # the choices: top folders, one sentence each
photos = "a photo taken with a camera of real people, places or things"
screenshots = "a capture taken inside the screen of a phone or computer: an app, a website or a chat as shown, no bezel, no hands"

endpoints = ["workers"]                      # where descriptions come from (under [describe]): the hosted model

[describe.names]
max_words = 4
drop = ["unknown", "indoor", "object", "scene", "various", "photo", "image", "app"]
hyphenated = []                              # words whose hyphen stays; any other hyphen splits words
connectors = ["am", "an", "bei", "im"]       # a city is cut before one: "frankfurt am main" -> frankfurt
part_words = 2                               # the most words one part gives (a free text part is not cut)
least_words = 2                              # a shorter name is filled from the answer's keywords
```

A name is composed by code from the picture's stored parts (the answer's fields, plus the Gallery's `city` and
`people_named`): each slot of the profile's `name` takes the first of its parts that gives a word. A part is plain
words (the model answers `glass bowl`, never `glassbowl`), at most `part_words` of them, except a free text part such
as a printed title; the name has at most `max_words`, lowercase ASCII words joined by `_` (umlauts and `ß` written
out, other accents stripped, in the name only: the description keeps the text as it is). A word is left out when it
is dropped, has a digit, repeats a stem already in the name, is the category's own word, or is not said in the same
answer's caption or keywords (the Gallery's facts and printed text parts are not checked): that keeps garbage tokens out without a
dictionary. A name shorter than `least_words` is filled from the keywords. The parts are kept in the record, so `cimx names` can compose
every name again under changed rules without a model call (a dry run lists old and new; `--apply` writes the records).
Descriptions come from the hosted model (`workers`), under the daily meter; the credential is read from
`CLOUDFLARE_ACCOUNT_ID` and `WORKERS_AI_TOKEN` in the environment. The picture sent is the Gallery's preview shrunk
to 512 pixels on its long edge. A word with a digit never enters a name: a number only tells a stack's members
apart, and a date is a folder level.

A top folder declared `ours_only = true` (`photos`) takes our own pictures only: a received picture (one in a source
album declared `ours = false`) is never placed there, whatever the classifier calls it. Such a picture is not
described; `cimx hunt --state DIR` lists it as `received-no-place` (received, no place decided) with the classifier's
category. Trees about the kind of picture (screenshots, memes, ephemera and the like) take received pictures.

The classifier is a hosted decision model (Clef-Flash on Workers AI, under the same daily meter): one closed question
with the declared categories as its choices, the picture (at `edge` pixels) before the facts the Gallery knows, and a
probability for each choice in the answer. It is asked only about a picture no free step settles, once per picture
and question (the verdicts are kept in `DIR/classified.json`). A verdict at or above the threshold settles the
category: `--apply` gives the picture and its stack's members that top folder's tag, and the keeper completes the
levels it can read. Below the threshold the picture is never guessed: it is not described, and
`cimx hunt --state DIR` lists it as `needs-classifier` with its best category and the probability in percent.
`--ids FILE` takes exactly the pictures a file lists (one id a line), in that order, for a sample chosen beforehand.

### Renaming a picture for real

The Gallery cannot change a stored file name, so `cimx name <id> <new name> --state DIR --apply` deletes the picture
for good and uploads it again under the new name, with everything attached carried over: tags, albums and album
covers, individual share links (same key and slug), description, rating, date taken and time zone, place,
favourite, visibility, live photo link, edits and adjustments, key-value metadata, the stack and its lead, memories,
the duplicate group, faces and who they are, people's cover faces, and "keep" decisions of the clean-up queues. The
original is held on disk (checksum checked) until a record of the new picture compares equal to the old one's. Each
step is journalled, so a rename stopped anywhere resumes where it stopped (an upload refused because the old picture
still exists deletes it first; a deleted picture whose upload failed is uploaded from the held file). A rename is
refused when something would be lost: a change of file type, the trash, an external library, another account's
picture, a video's faces (hand-edited sightings cannot be recreated), a library shared with a partner, an album with
other members or with comments or likes on the picture, a shared space, and an archived or hidden picture while any
memory exists (the Gallery lists a memory's pictures from the timeline only). Without `--apply` it says whether the
picture may be renamed and prints what would be carried.

The helper (`cimx keep --serve --renames DIR`) takes `POST /rename` with `{"id": ..., "name": ...}`: it answers the
preflight at once (`202`, or `409` with the reason) and renames after it, one rename at a time, resuming unfinished
ones on every wake. The drive sends a new file name there (setting `layout.renamer`, `http://host:port/`); without a
helper, or while it cannot be reached, a rename is refused (`EPERM`), so nothing is left half done.

`cimx names --files --state DIR [--apply]` gives described pictures their composed names as file names, for real, but
only where no person named the file: a name made of machine words (`img`, `camphoto`, `screenshot`, declared in
`[describe.names] machine_words`), digits, UUIDs and hexadecimal runs, or a name this machinery composed earlier. The
members of a stack share the lead's name with a number (`lake_mountains_1.jpg`, `lake_mountains_2.jpg`). With
`--renames` on the same state folder as `--describe`, the helper does this after each describing pass.

### Themes: values proposed by machine, adopted by a person

A level whose values nobody has listed yet (the themes of `photos`, the fields of `inspirations`) is declared as
proposed by machine:

```toml
[[themes]]
folder = "photos"
kind = "theme"
max = 12        # at most this many values (default 12)
least = 0.02    # each held by at least this share of the folder's described pictures (default 0.02, at least two)
```

`cimx themes --state DIR` makes a proposal from the words the describing step kept for each picture of the folder
(its keywords, and its setting and subject parts), without a model call: the word held by the most pictures becomes
the first value, its pictures are set aside, the word held by the most of the rest the next, and so on. Words that
are tags already, dropped words and digits are left out. The proposal (values, how many pictures each, a few examples,
and the value each picture would get) is kept in `DIR/themes/<folder>.<kind>.json` and printed with the declaration
lines that would adopt it. Nothing is tagged by a proposal.

A value is adopted when a person writes it into the kind's `tags` in the declaration. From then on, `cimx themes
--state DIR --apply` (and the helper after each describing pass) gives each adopted value to the folder's pictures
that carry no value of that kind: the value the proposal gave the picture, if it is adopted, else the first adopted
value whose word the picture's description names. A value that is only proposed is never given.

### Commands

```sh
cimx check layout.toml                  # validate; print the skeleton it defines (no server needed)
cimx apply -d layout.toml               # the declared tags Immich lacks (dry run)
cimx apply -d layout.toml --apply       # create them; running it again creates nothing
cimx keep -d layout.toml                # one pass of the keeper (adds tags only)
cimx keep -d layout.toml --serve --describe DIR   # the helper; each keeper pass followed by a describing pass
cimx stack -d layout.toml [--apply]     # the stacks the rules would make (dry run), or make them
cimx describe -d layout.toml --state DIR [--limit N] [--spread | --ids FILE | --levels] [--preview | --apply]   # plan, preview, or describe
cimx names -d layout.toml --state DIR [--apply]                   # names composed again from stored parts
cimx names -d layout.toml --state DIR --files [--apply]           # machine-named files renamed to their names
cimx name -d layout.toml <asset id> <new name> --state DIR [--apply]   # rename one picture for real
cimx themes -d layout.toml --state DIR [--apply]  # propose theme values; with --apply give the adopted ones
cimx retire -d layout.toml ~/old/pictures   # proof that every picture and video below is in the Gallery (exit 2 if not)
cimx hunt -d layout.toml [--state DIR]  # pictures and albums the tree cannot place, and albums other users own
cimx explain -d layout.toml screenshots/laptop/2026   # the tags a folder stands for
cimx where -d layout.toml <asset id>    # every path a picture shows at
cimx rmdir -d layout.toml screenshots/laptop [--apply]   # what deleting that folder does (dry run), or do it
cimx rename -d layout.toml laptop notebook [--apply]     # the declaration after a tag rename, or rename it in Immich
cimx case -d layout.toml [--apply]      # what lowering every tag and album name takes (dry run), or do it
cimx status --mount ~/images [--state DIR] [--renames DIR] [--hunt] [--prom]   # the drive's state as JSON (or Prometheus text), for a reporter
```

`cimx status` prints one JSON object whose field names stay: `schema` (2), `mounted`, `online`, `outbox_waiting`,
`outbox_failed`, `uploads_failed`, `renames_in_flight` (the renames not finished in the rename state folder given with
`--renames`, else `null`), `pending_albums`, `hunt` (counts by fault, with `--hunt`), `describe_units_used` (from the
meter's ledger in the state folder), `describe_units_ceiling` and `describe_pictures_waiting` (both with `--hunt`). A
field that cannot be known is `null`, never missing; new fields may be added, a changed meaning is a new `schema`.

`--prom` prints Prometheus text instead: a gauge for each field, with its help and type (`cimx_drive_mounted`,
`cimx_drive_online`, `cimx_outbox_waiting`, `cimx_outbox_failed`, `cimx_uploads_failed`, `cimx_renames_in_flight`,
`cimx_pending_albums`, `cimx_hunt_findings{fault="..."}`, `cimx_describe_units_used`, `cimx_describe_units_ceiling`,
`cimx_describe_pictures_waiting`). A field that is `null` is left out. The drive and the helper write the same text
themselves, so a reporter needs no call, as `cimx.prom` in their state folders (through a temporary file and a rename):

| Written by | Into | When | Series |
|---|---|---|---|
| The drive | Its state folder | The connection changes, a save is queued, sent or refused, the empty albums change, a library it has read is laid out | `cimx_drive_online`, `cimx_outbox_waiting`, `cimx_outbox_failed`, `cimx_uploads_failed`, `cimx_pending_albums`, `cimx_hunt_findings{fault="..."}` (the hunt's counts by fault, once a library has been read) |
| The helper (`cimx keep --serve --describe DIR`) | `DIR` | After each pass | `cimx_describe_units_used`, `cimx_describe_units_ceiling`, `cimx_renames_in_flight` (of its `--renames` folder, when it has one) |

Each writes only what it knows, so the two files never carry the same series. A file holds the state as of the last
change, and its age is that state's age. Writing it never fails an operation: when it cannot be written, the drive or
the helper logs a warning and goes on. The helper's state folder is its own: when it is the drive's, the later write
replaces the other's file.

The server and an API key come from `--server` and `--key-file` (a file readable by its owner only), or
`CIMX_SERVER` and `CIMX_KEY_FILE`; the declaration from `-d` or `CIMX_DECLARATION`. `--json` prints JSON. `cimx` logs
to stderr (a service's journal): passes, warnings and every refusal with its reason; `CIMX_LOG` sets the level
(`error`, `warn`, `info`, the default, `debug` or `trace`). The key
needs `tag.read`, `asset.read`, `album.read` and `user.read`, and `tag.create` for `apply --apply`.

The drive shows the tree once `layout.file` points at the declaration
(`immich-mount configure set layout.file ~/layout.toml`): the root then holds the declared folders instead of the
sections.

### Saving into the tree

| You do | What happens |
|---|---|
| Save or copy a picture into a folder | It is uploaded and gets exactly that folder's tags: in `screenshots/laptop/2026`, the tags `screenshots`, `laptop` and `2026`; in `screenshots/laptop`, only the first two. `close()` returns once the server has it |
| Save a picture the library already has | `duplicates = "add"`: the existing picture gets the folder's tags. `"refuse"`: the save fails with "File exists". A picture back from the trash counts as new |
| Save under a temporary name and rename it (`.part`, `.tmp`, `.temp`, `.crdownload`, `~`, and GIO's and rsync's names) | Held until it has its final name, then uploaded once |
| Make a folder in a tag folder | It is an album, placed where it was made. Until its first picture it exists only on this computer; that picture makes the album in Immich. A name a folder there already has is refused, a declared tag folder's included. No folders at the root, none inside an album |
| Save a picture into an album folder | Uploaded, given the tags of the album's place, and added to the album |
| Save or copy a picture into a stack folder | Uploaded (or, in an `add` folder, the picture the library has), given the tags of the stack's place, and added to the stack as its last member, so it takes the next number when the naming pass names it. The Gallery adds to no stack, so the stack is made anew with the lead first (it gets a new id; a picture in another stack leaves that one first) |
| Make a folder beside a stack folder | An album, as in any tag folder: a folder made in the tree is never a stack. None inside a stack folder |
| Save while the server cannot be reached | The file waits in an outbox in the drive's data folder, written to disk before `close()` returns, and goes up when the server is back (oldest first); one the server then refuses is kept in `outbox/failed/`. Folders, deleting, moving and renaming are refused while offline (see "Without the server") |
| Save a file that is not a photo or video | Refused before a byte is copied ("Operation not supported") |
| Save `desktop.ini`, `.DS_Store`, `Thumbs.db` or `._*` | Accepted and thrown away: nothing is uploaded, nothing is shown |

### Changing the tree

| You do | What happens |
|---|---|
| Delete a file | `delete = "picture"`: the picture goes to Immich's trash and shows nowhere. `"tag"`: the top folder's tag comes off (in an album folder: the album membership), and the picture stays wherever else it shows; one that would then show nowhere goes to the trash with its tags |
| Delete a tag folder (`rmdir`, also when not empty, or `cimx rmdir`) | Its tag comes off every picture in it and below it (in a `strict` tree also their deeper levels' tags that no other top folder of theirs uses). A picture that would then show nowhere but in the folders above goes to the trash instead, with its tags, so restoring it puts it back. The folder itself is declared, so it is still there, empty |
| Delete an album folder | The album is deleted; its pictures stay, with their tags |
| Delete a file in a stack folder | As in any folder of that top folder (`delete = "picture"` or `"tag"`); the rest of the stack stays. `rm -r` on a stack folder so trashes its members file by file, and the folder goes with its last member |
| Delete a stack folder (`rmdir`) | As an album folder: the stack is deleted; its pictures stay, with their tags, and show as plain pictures |
| Move a picture into a stack folder | The tags change as for any move to the stack's place, then it joins the stack as its last member (as saving into it does) |
| Move a picture out of a stack folder | It leaves the stack and shows as a plain picture where it lands. The lead leaving hands the lead to the next member first (the Gallery refuses to remove a lead); a stack left with one member is deleted |
| Rename a stack folder in place | The lead's file name is renamed for real, keeping its number and extension (`alps` makes `alps_1.jpg`), by the helper as for a file; without one, "Operation not permitted". A stack folder cannot be moved elsewhere |
| Move a file to another folder | The old folder's tags that the new one lacks come off, the new one's go on; album folders add or remove the membership. Across top folders too |
| Move a tag folder into another folder (same name) | Every picture in it changes the tags of the two paths; deeper tags stay |
| Move an album folder | Its pictures change the tags of the album's place |
| Rename a tag folder in place | The tag is renamed in Immich, so every top folder that uses it follows. Other drives follow by the tag's id; the declaration must be changed to match: the drive writes the declaration it implies to `declaration.proposed.toml` in its state folder, and `cimx rename <old> <new>` prints it |
| Rename an album folder | The album is renamed |
| Copy a file inside the drive | It reads the picture and saves it into the target folder: in an `add` folder it gets that folder's tags, still one picture; in a `refuse` folder it fails with "File exists" |
| Rename a file | The picture is renamed for real by the helper (below, "Renaming a picture for real"); without a helper, while it cannot be reached, or where something would be lost, "Operation not permitted" |
| Save over a picture (write it from the start, or save a new file and rename it onto the picture's name, as editors do) | A new version: the new bytes are uploaded under the old picture's file name and get the folder's tags; the old picture's own items (tags, albums and covers, share links, memories, description, rating, favourite, visibility, key-value metadata, the stack, and the date and place where the new file has none) are carried over; the old picture goes to the trash, never purged. Faces, edits and adjustments belong to the old pixels and stay with it. Saving the same bytes again changes nothing. Writing into the middle of a picture (without truncating it) is refused |

A move that is not one of these is refused, never answered with "cross-device link": a program would then copy and
delete file by file, and a delete of a picture is a delete. Top folders come from the declaration and cannot be
deleted, moved or renamed in the drive.

Changes made in Immich show within one poll of the mount (ten seconds): its tag list is watched, and with a session
also each picture's metadata, which a tag change rewrites. With an API key, a tag put on or taken off a picture in
Immich shows within the layout's freshness window (ten minutes).

### Names are lower case

Every name the drive and `cimx` make or accept is lower case: tags and tag folders (a declaration with an upper-case
folder or tag is refused), albums made or renamed in the tree, a new picture's file name, and the names `cimx name`,
the helper and the machine names give. The Gallery's tag and album names are read in lower case, so two names that
differ only by case are one name: a picture tagged `Screenshots` shows in `screenshots`, and the phone's system
albums count as sources whatever their case. In the tree a name is looked up without case and finds the lower-case
folder or file; making a folder whose name differs only by case from one there finds that one (`mkdir` answers "File
exists", and the program saves into it), never a second folder.

Operating systems and apps save into their own folders in the Pictures folder, which the tree stands in for. An
alias sends such a folder's name, at the root, to the top folder its pictures belong in; the alias is never listed,
it only answers a lookup, so a program that makes `Camera Roll` and saves into it saves into `photos`. Aliases are
declared:

```toml
[[aliases]]
name = "Camera Roll"                # matched without case
folder = "photos"                   # a top folder
```

Without any declared, a built-in set applies (each only when its folder is declared): `Screenshots` and `Screen
Recordings` to `screenshots` (Windows' Snipping Tool, GNOME and KDE screen captures, the phone's album of that name),
`Camera Roll` and `Camera` to `photos` (Windows' Camera app, GNOME Snapshot and Cheese). A name with no alias, such as
Windows' `Saved Pictures`, is refused at the root.

Names the Gallery already holds in upper case are lowered by `cimx case`: a dry run unless `--apply` is given, it
prints one line per step; `--album <name>` (repeatable) narrows it to those albums and their twins and touches no tag.
A name with no twin is renamed. Twins that differ only by case are merged into one, and the one kept is renamed after
the merge: of tags the one already in lower case (else the oldest), of albums the one not in lower case (oldest
first). The reason is Immich's mobile app: its album sync creates the server album under the phone's
own name (`Screenshots`), remembers its id and finds it again by that id, and by the exact name only once the link is
gone; renaming the phone's album keeps the link, deleting it makes the phone create it again. The twin's pictures get
the kept tag or join the kept album, and only then is the twin deleted (an album's pictures stay). What cannot be
merged without loss is listed and left for a person: an album that is shared or has a share link, one another account
owns, a tag with tags below it. A twin album's description is dropped, and the dry run shows it. Running it again is
safe. The keeper does the same by itself when served with `--case`: every pass an event wakes first lowers a tag or
album that came in upper case and merges its twins; with nothing in upper case that costs two listings.

### Reading the library

The drive reads the library whole (one search per tag and per album) and lays it out at once; visits within ten
minutes cost no request. A large library read from afar takes longer than a program waits for a folder, so no visit
waits for a read: the layout held answers at once, however old, while the read runs in the background. After a
restart that is the library the last run kept (`layout-cache.json`), so the tree looks as it did before the restart.
Only the very first start, with nothing kept, has nothing to show: one visit waits up to two seconds for the first
read, and until it lands the declared folders answer, empty. When a read lands the drive tells the mount, and the
next visit shows it. A slow server makes the tree old, never an error and never slow. A read that fails leaves the
layout held and logs why; the start logs what the kept library holds, or why there is none.

A declared folder whose tag Immich does not have yet (before `cimx apply`) is there, empty, and takes files: the
tag is made with the first file saved into it. Every refusal and every listing that fails is logged with its reason
in the drive's journal.

### Without the server

The drive keeps what it needs in its state folder (`~/.local/share/immich-mount/cimx/<host>-<port>/`), so it is
useful while Immich cannot be reached, a restart included:

| Kept | In | While the server cannot be reached |
|---|---|---|
| The library as last read | `layout-cache.json`, written durably after every read of the library and loaded at start | Folders list their pictures as that read had them, however long ago it was (a restart with no read behind it lists the declared folders, empty). Changes made in Immich meanwhile show once the server answers |
| Saves | `outbox/`: the file and what it is, on disk before `close()` returns | They wait and go up oldest first when the server is back; a file the server cannot be reached for stays in place, one it refuses moves to `outbox/failed/` |
| Albums made in the tree | `pending-albums.json` | They stay until their first picture |
| Stacks | `layout-cache.json`, with the library | Stack folders list their members as the last read had them; a save into a stack folder waits in the outbox and joins the stack when it goes up (if that stack was made anew meanwhile, the save is kept in `outbox/failed/`) |

What needs the server is refused at once, with the reason ("the Immich server cannot be reached: deleting a picture
needs the server"), and nothing is queued for later: making a folder, deleting a picture or a folder, moving a picture
or a folder, renaming a picture or a folder. An empty album made on this host needs no server and can still be removed,
moved or renamed.

### Building and testing

`cargo build`, `cargo clippy --all-targets -- -D warnings` and `cargo test` cover the drive and cimx; the GNOME, KDE
and Apple front ends stay in the tree but are not default members. The contract tests write to the server, so they
run only against a disposable one. The `contract` workflow (started by hand) runs `.ci/contract.sh`, which signs up an
administrator on a disposable server at `127.0.0.1:2283` (on the CI hosts it starts on the first request and goes
after ten idle minutes), makes an API key and runs the tests with it; the test pictures are small PNGs the tests make.
By hand, against upstream's lab server (`lab/immich-server/`):

```sh
set -a; . lab/immich-server/.env.local; set +a
CIMX_DISPOSABLE=1 cargo test -p cimx --test contract -- --ignored --test-threads=1
```

## What it does

- **Your library as folders:** the timeline by year and month, albums, people and places, and your favorites and
  archive if you switch them on, named the way Immich names them.
- **Thumbnails from the server,** so browsing a folder never downloads the photos in it.
- **Originals on demand:** a file is fetched only when a program opens it, and only the parts it reads. A video
  seeks without downloading the whole file. On the Mac a file is downloaded whole when opened, and Finder's Remove
  Download frees it again. Folders you have visited stay browsable offline.
- **Uploads by copy and move:** drop photos and videos into **Upload** and they are uploaded unchanged, then show
  in Photos by their own date. Drop a whole folder and you are asked whether its folders become albums too. Every
  other folder is a read-only view of the library. A move never loses a photo: the file manager keeps the source
  until Immich has the file, and anything that fails to upload is kept.
- **Changes in Immich show within seconds,** in an open folder after a refresh.
- **Open in Immich:** right-click a photo, album, person or place to open its page in Immich's web app, or copy
  its link. A photo opens in the album, person or place you found it in.
- **Works with other Immich apps:** Immich Mount takes part in
  [Immich Crosslink](https://jakob.hviid.phd/immich-crosslink/), an open way for Immich apps on one computer to show
  each other's photos, albums, people and places. Right-click a photo, album, person or place and choose **Show in
  *app*** to open that same item directly in another app that takes part; the other way round, the same item chosen
  in such an app opens in the drive, selected.
  In Finder it is one item, **Show in Another App…**, which sends to the one app there is or asks which.
  **[Immich Gallery](https://github.com/IGOLz/ImmichGallery)**, a native Immich client for macOS, is the second app
  to take part: its support is proposed upstream
  ([IGOLz/ImmichGallery#47](https://github.com/IGOLz/ImmichGallery/pull/47)), and the apps that take part are
  listed on the [protocol's page](https://jakob.hviid.phd/immich-crosslink/participants.html).
- **One app, native on each desktop:** it opens in GTK and libadwaita on GNOME and in Kirigami on KDE Plasma, to sign
  in, choose what to show, and see the status. A tray icon shows how it is connected, in KDE Plasma's system tray and
  in GNOME's top bar where the AppIndicator extension is on.
- **Native on the Mac:** a menu bar app, with the library in Finder's sidebar through Apple's File Provider, as
  iCloud Drive's is.
- **Sign in your way:** with your server's single sign-on in your own browser (passkeys and password managers work as
  usual), with email and password, or with an API key. The credential stays in your keyring (GNOME Keyring or
  KWallet) or the Mac's Keychain.
- **In your language:** the apps speak English and 20 more of the world's most spoken languages, Danish among
  them.
- **On Linux, a command line and a background service** (`immich-mount`, a FUSE filesystem written in Rust), which
  also run headless, without a desktop.

```text
~/Immich/                       (on the Mac: Immich Mount in Finder's sidebar)
├─ Photos/2024/03 March/2024-03-15 14.32.07.jpg
├─ Albums/2023 - Summer trip/
├─ People/<Name>/
└─ Places/<Country>/<City>/
```

<table><tr>
<td><img src="docs/screenshots/files-root.png" alt="Immich Mount in the Files sidebar, with Albums, People, Photos, Places and Upload"></td>
<td><img src="docs/screenshots/files-places.png" alt="A city under Places, with photos named by when they were taken"></td>
</tr></table>

**What it does not do:** sync or mirror your library (libraries of hundreds of gigabytes stay on the server), edit,
rename or delete what is already in Immich, or replace Immich's own apps. Browsing photo by photo, search, faces,
sharing and editing stay in Immich's web and mobile apps.

## Install

### Linux

One app, which opens in the interface native to your desktop: Kirigami on KDE Plasma, GTK and libadwaita everywhere
else. With Homebrew (any Linux that has it, Bazzite included, with nothing layered onto the system), one command
installs all of it once the tap is trusted, and **Immich Mount** is then in the app grid:

```sh
brew trust --tap jakobhviid/tap   # once: Homebrew 6 and later load a third-party tap only when trusted
brew install jakobhviid/tap/immich-mount
```

Or from the [latest release](https://github.com/jakobhviid/immich-mount/releases/latest):

| System | Packages |
|---|---|
| Fedora 44 | `immich-mount-*.x86_64.rpm`, plus `immich-mount-gnome-*.rpm` (GNOME) or `immich-mount-kde-*.rpm` (KDE Plasma) |
| Ubuntu 26.04, Kubuntu 26.04 | `immich-mount_*.deb`, plus `immich-mount-gnome_*.deb` or `immich-mount-kde_*.deb` |
| Fedora 43, Ubuntu 24.04, Debian 13 | `immich-mount` (.rpm or .deb): the mount and the command line, without the app |
| A server, with Homebrew | `brew install jakobhviid/tap/immich-mount-headless`: the mount and the command line |
| Any other Linux | `immich-mount-*-linux-musl.tar.gz`, a static binary with its user service |

```sh
sudo dnf install ./immich-mount*.rpm      # Fedora
sudo apt install ./immich-mount*.deb      # Ubuntu, Debian
```

You need an Immich server at v3.2 or later (the current and previous minor release are supported), FUSE 3
(`fuse3`, which the packages pull in), and a keyring for the desktop. Other ways to install, and building the
apps from source: [WORKFLOWS.md](WORKFLOWS.md#1-install).

### Static Linux binaries (Forgejo)

Each release on this forge, `https://git.corbet.ch/corbet-libre/cimx/releases`, holds the drive and the command line as
two static x86_64 Linux executables, `immich-mount-v<version>-x86_64-unknown-linux-musl` and
`cimx-v<version>-x86_64-unknown-linux-musl`, and `SHA256SUMS`. They need nothing installed beyond FUSE 3 for the drive
(`fusermount3`), and they are what packagers fetch by version and checksum. They are built only when a release is
dispatched (`ccid release`), from a commit that carries its stamped version (`ci/version.sh --stamp`, committed with
`!no-release`; see AGENTS.md, "Versioning").

### macOS

For macOS 14 or later, on Apple silicon and Intel, signed and notarized by Apple. With Homebrew:

```sh
brew trust --tap jakobhviid/tap   # once: Homebrew 6 and later load a third-party tap only when trusted
brew install --cask jakobhviid/tap/immich-mount
```

Or download `immich-mount-<version>.dmg` from the [download page](https://jakob.hviid.phd/immich-mount/) or the
[releases](https://github.com/jakobhviid/immich-mount/releases), open it, drag **Immich Mount** into Applications,
and open it from there. Sign in, then switch Immich Mount on, once: click Open in Finder, then Enable at the top of
the Finder window. It lives in the menu bar, and your library in Finder's sidebar. It updates itself.

<table><tr>
<td><img src="docs/screenshots/mac-finder.png" alt="Immich Mount in Finder's sidebar, with Albums, People, Photos, Places and Upload"></td>
<td><img src="docs/screenshots/mac-places.png" alt="A town under Places in Finder, its photo named by when it was taken"></td>
</tr></table>

<table><tr>
<td><img src="docs/screenshots/mac-menu.png" width="277" alt="The menu bar item's menu: connected to the server, its version, the account and when it last checked, then Open in Finder, Settings, Check for Updates, Sign Out, About and Quit"></td>
<td><img src="docs/screenshots/mac-settings.png" width="296" alt="The Settings window: open at login, automatic updates, the sections and the date folders"></td>
</tr></table>

## Getting started

**On a Linux desktop,** open **Immich Mount** from the app grid, enter your server's address and sign in. Choose the
sections you want, and the library opens in Files or Dolphin. The app starts the mount itself, and it mounts again
at every login.

<table><tr>
<td><img src="docs/screenshots/app-connect.png" alt="Immich Mount asking for the server address"></td>
<td><img src="docs/screenshots/app-sign-in.png" alt="Sign-in methods offered by the server: single sign-on, email and password, API key"></td>
<td><img src="docs/screenshots/app-setup.png" alt="First run: which sections the drive shows, and where it goes"></td>
</tr></table>

Signed in, the app's window is its pages, in a sidebar: Status, then General, Folders, Other Apps and Account.

<table><tr>
<td><img src="docs/screenshots/app-status.png" alt="The Status page beside the sidebar: the library is in Files, with Open in Files and Unmount"></td>
<td><img src="docs/screenshots/app-preferences.png" alt="The Folders page: each section with its switch and its date folders, then album and file names"></td>
</tr></table>

While it is mounted, its icon sits in the tray: in KDE Plasma's system tray, and in GNOME's top bar where the
AppIndicator extension is on (Ubuntu and Bazzite have it). One click shows how it is connected, as the Mac's menu bar
item does:

<table><tr>
<td><img src="docs/screenshots/gnome-tray.png" width="440" alt="The tray icon's menu in GNOME's top bar: connected to the server, its version and the account, then Open in Files, Settings… and Open Immich Mount, Sign Out… and Quit"></td>
<td><img src="docs/screenshots/kde-tray.png" width="340" alt="The tray icon's menu in Plasma's system tray: connected to the server, its version and the account, then Open in Dolphin, Settings… and Open Immich Mount, Sign Out… and Quit"></td>
</tr></table>

On KDE Plasma, the same app opens in Kirigami, puts the mount in Dolphin's Places, and offers to let Dolphin show
the thumbnails:

![An Immich album in Dolphin, with thumbnails from the server and Immich Mount in Places](docs/screenshots/dolphin-album.png)

<table><tr>
<td><img src="docs/screenshots/kde-sign-in.png" alt="The KDE app's sign-in page: single sign-on, email and password, API key"></td>
<td><img src="docs/screenshots/kde-setup.png" alt="The KDE app's first run: sections, location, and Show thumbnails for Dolphin"></td>
</tr></table>

<table><tr>
<td><img src="docs/screenshots/kde-status.png" alt="The KDE app's Status page beside its sidebar: the library is in Dolphin, with Unmount and Show thumbnails"></td>
<td><img src="docs/screenshots/kde-preferences.png" alt="The KDE app's Folders page: each section with its switch and its date folders, then album and file names"></td>
</tr></table>

**From a terminal,** or on a machine without a desktop:

```sh
immich-mount login --server https://photos.example.org   # single sign-on: open the printed address in a browser
immich-mount mount                                       # mount now, and at every login
immich-mount status                                      # or: immich-mount doctor, when something is wrong
```

`--password` signs in with email and password instead, and `--api-key` with an API key. Everything else, from
settings to troubleshooting and uninstalling: [WORKFLOWS.md](WORKFLOWS.md).

## Status

New. Both Linux desktops are tested from a fresh install in Fedora 44 VMs (GNOME 50 and Plasma 6.8) against a real
Immich server, and the packages install and remove cleanly on Fedora 43 and 44, Ubuntu 24.04 and 26.04, and
Debian 13. Releases follow semantic versioning: a change that breaks settings or behaviour bumps the major
version.

The macOS edition is new: signed and notarized, and tested on macOS 27 against a real Immich server. Not there
yet: packages in COPR and the AUR, and a Flatpak.
[ROADMAP.md](ROADMAP.md) has the plans and the open questions.

## Documentation

| File | What |
|---|---|
| [WORKFLOWS.md](WORKFLOWS.md) | What you run: install, sign in, status, doctor, settings, uploading, troubleshooting |
| [SPEC.md](SPEC.md) | Exactly what it does: the mount's layout, names, content, thumbnails, uploads, sign-in, settings, CLI, D-Bus |
| [ARCHITECTURE.md](ARCHITECTURE.md) | How it is built, and why: every design decision with its reasons |
| [PRINCIPLES.md](PRINCIPLES.md) | The invariants, and what earned them |
| [ROADMAP.md](ROADMAP.md) | Milestones, open questions, ideas parked on purpose |
| [DESIGN.md](DESIGN.md) | How it looks: the icons on each platform, the colours, the website, the screenshots |
| [AGENTS.md](AGENTS.md) | How to contribute: rules, the build, the checks before a push, and the test lab |
| [CREDITS.md](CREDITS.md) | Who this builds on |
| [SECURITY.md](SECURITY.md) | How to report a vulnerability, and what Immich Mount keeps on your machine |

`immich-mount --llm` prints all of this, plus the command reference, from the binary itself.

## Contributing

Bug reports and pull requests are welcome. Start with [AGENTS.md](AGENTS.md): it holds the rules (for people and AI
agents alike), how to build in a Fedora toolbox, and the checks that must pass before a push. Behaviour changes
ship with their doc change. Tests on real desktops run in disposable VMs on an Incus host (`lab/`), with the
procedures in `.claude/skills/`.

## Credits

- Inspired by **[Kartax/immich-desktop-app](https://github.com/Kartax/immich-desktop-app)**, which shows an Immich
  library as a drive in Finder on macOS. Thank you, Kartax.
- The Immich API layer started from **[immich-rs](https://github.com/boul2gom/immich-rs)** (MIT), and learned the
  rest of the API from **[ImmichGallery](https://github.com/IGOLz/ImmichGallery)** and **[Mimick](https://github.com/nicx17/mimick)**.
- The Mac app switches its Finder location on the way **[Proton Drive](https://github.com/ProtonDriveApps/mac-drive)**
  does, with Finder's own Enable button.
- **[Immich](https://github.com/immich-app/immich)**, the server all of this talks to; Open in Immich follows its
  web app's own paths.
- The photographers on **Wikimedia Commons** whose freely licensed photos fill the test server and the screenshots
  ([credited one by one](lab/immich-server/fixtures/ATTRIBUTION.md)).

More, including similar projects: [CREDITS.md](CREDITS.md).

## AI disclosure

Parts of this project were written with the assistance of AI coding agents. All changes are reviewed by the maintainer.
The translations into 20 languages were made by an AI model: if you speak one of them, corrections to its
`po/<language>.po` are very welcome. This is the single place that fact is disclosed; it is deliberately kept out of the
commit history.

## License

[MIT](LICENSE). Code adapted from other MIT projects keeps its notice in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). cimx's own parts are licensed as the section "cimx" above says.
