//! The `cimx` command: check a declaration, create its tags, hunt faults in the tags, and say what a folder stands for
//! or where a picture shows.
//!
//! Results go to stdout (JSON with `--json`), messages to stderr; the exit code is 0 when the command did what it was
//! asked, findings included, and 1 on an error.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use immich_api::{Client, Credential};
use immich_mount_core::tree::{extension_names, ExtensionListing};

use cimx::declaration::Declaration;
use cimx::drive::Drive;
use immich_mount_core::tree::TreeExtension;
use cimx::gallery::{create_tags, missing_tags, read_library};
use cimx::layout::{build, explain, folder_removal, Layout, Library};

const USER_AGENT: &str = concat!("cimx/", env!("CARGO_PKG_VERSION"));

#[derive(Parser)]
#[command(name = "cimx", version, about = "Immich tags as a folder tree")]
struct Cli {
    /// The Immich server, such as https://photos.example.org.
    #[arg(long, global = true, env = "CIMX_SERVER")]
    server: Option<String>,
    /// A file, readable by its owner only, holding an API key.
    #[arg(long, global = true, env = "CIMX_KEY_FILE")]
    key_file: Option<PathBuf>,
    /// The declaration. `keep` also takes several (repeat the option, or separate them with `:`): one keeper then serves
    /// the trees of images and of videos with one state and one daily ceiling. Every other command takes one.
    #[arg(short, long, global = true, env = "CIMX_DECLARATION", value_delimiter = ':')]
    declaration: Vec<PathBuf>,
    /// Print results as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check a declaration and print the tree skeleton it defines. Needs no server.
    Check { file: PathBuf },
    /// Create the declared tags Immich does not have, and with --keeper the Gallery workflows that wake the keeper at
    /// that URL. A dry run unless --apply is given.
    Apply {
        #[arg(long)]
        apply: bool,
        /// The keeper's address, as the Gallery reaches it (`http://host:port/`).
        #[arg(long)]
        keeper: Option<String>,
    },
    /// The stacks the rules would make (bursts, series the Gallery finds similar, its duplicate groups); with --apply
    /// they are made.
    Stack {
        #[arg(long)]
        apply: bool,
    },
    /// Describe pictures (newest first, one per stack). A dry run lists what would be described, its category and
    /// where it came from, the endpoint and the estimate; --preview calls the declared endpoints (the hosted one with
    /// CLOUDFLARE_ACCOUNT_ID and WORKERS_AI_TOKEN from the environment, under the daily meter) and writes nothing to
    /// the Gallery; --apply also writes descriptions and records.
    Describe {
        /// The state folder: the meter's ledgers and what was described.
        #[arg(long)]
        state: PathBuf,
        #[arg(long, default_value_t = 25)]
        limit: usize,
        /// Call the declared endpoints under the meter and write nothing to the Gallery: shows descriptions and names.
        #[arg(long, conflicts_with = "apply")]
        preview: bool,
        /// Take the pictures in turn from each category.
        #[arg(long)]
        spread: bool,
        /// Take exactly the pictures whose ids this file lists, one per line, in that order.
        #[arg(long, conflicts_with = "spread")]
        ids: Option<PathBuf>,
        /// Only ask for the level values (theme, occasion, ...) that pictures described before are still missing,
        /// from the closed lists: cheaper than a description, the same meter and ceiling, nothing else written.
        #[arg(long, conflicts_with_all = ["spread", "ids"])]
        levels: bool,
        #[arg(long)]
        apply: bool,
    },
    /// Compose every described picture's name again from its stored parts (no model call): lists old and new; with
    /// --apply writes the new names into the records.
    Names {
        #[arg(long)]
        state: PathBuf,
        /// The files instead: rename every described picture whose file name a machine made to its composed name, for
        /// real (a dry run lists them).
        #[arg(long)]
        files: bool,
        #[arg(long)]
        apply: bool,
    },
    /// Prove that a folder kept the old way may go: every picture and video below it is in the Gallery by its
    /// checksum (reads only). Lists what is missing, only in the trash, refused, unreadable, and the files that are no
    /// picture or video. Exit 0 when every picture and video is kept, 2 when not.
    Retire {
        folder: PathBuf,
    },
    /// Propose the values of each declared `[[themes]]` level (the themes of `photos`, say) from the described
    /// pictures' words, without a model call; the proposal is kept in DIR and printed with the declaration lines that
    /// would adopt it. With --apply, the values a person has declared among the kind's tags are given to the folder's
    /// pictures that carry none (a proposed value that is not declared is never given).
    Themes {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// Tag what the tree cannot place yet (rules, album places, complete folders from the pictures' own data), once;
    /// with --serve, as a helper woken by HTTP requests on the socket systemd passes (or --listen), ending when idle.
    Keep {
        #[arg(long)]
        serve: bool,
        /// List the tags it would add and the catch-alls it would take off, and count the pictures per top folder and the
        /// ones no folder shows; put none on.
        #[arg(long)]
        dry_run: bool,
        /// Without --serve: the classifier's state folder (as `describe --state`). Its kept verdicts count, and a
        /// picture it has not answered yet waits for it. Without it nothing waits: the classifier is taken to be unsure
        /// of everything, so a dry run shows what the soft rules, the fallbacks and the catch-alls place by themselves.
        #[arg(long, conflicts_with = "serve")]
        classified: Option<PathBuf>,
        /// Without a socket from systemd: the address to listen on.
        #[arg(long)]
        listen: Option<String>,
        /// Seconds without a request after which the helper ends; 0: it never ends (a long-running service).
        #[arg(long, default_value_t = 60)]
        idle: u64,
        /// With --serve: after each keeper pass, describe the waiting pictures under the daily meter, with this state
        /// folder (the hosted endpoint's CLOUDFLARE_ACCOUNT_ID and WORKERS_AI_TOKEN from the environment).
        #[arg(long, requires = "serve")]
        describe: Option<PathBuf>,
        /// With --serve: rename pictures for real on `POST /rename`, journalled in this state folder.
        #[arg(long, requires = "serve")]
        renames: Option<PathBuf>,
        /// With --serve: each pass first lowers a tag or album name that came in upper case and merges its case twins
        /// (as `cimx case --apply`), so a phone's new album is lowered by the event that brought it.
        #[arg(long, requires = "serve")]
        case: bool,
    },
    /// Give a picture a new name for real: it is deleted for good and uploaded again under the name, with everything
    /// attached carried over and compared; refused when something would be lost. A dry run says whether it may be
    /// renamed and what would be carried; --apply renames (or resumes a rename a stop left unfinished).
    Name {
        asset_id: String,
        new_name: String,
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// List pictures and albums whose tags keep them out of the tree; with --state, an untagged picture the classifier
    /// was not sure of is listed as needing it, with its best category.
    Hunt {
        #[arg(long)]
        state: Option<PathBuf>,
    },
    /// The tags a folder stands for, by its path below the root.
    Explain { path: String },
    /// Every path a picture shows at, by its Asset id.
    Where { asset_id: String },
    /// Take a folder away, as `rmdir` in the drive does: a tag folder's pictures lose its tags (those that would then
    /// show nowhere else go to the trash, with their tags); an album is deleted. A dry run unless --apply is given.
    Rmdir {
        path: String,
        #[arg(long)]
        apply: bool,
    },
    /// The drive's state as JSON with stable field names, for a reporter: mounted, online, the outbox, failed uploads,
    /// empty albums waiting here, the renames not finished (with --renames), and with --hunt the hunt's counts. Needs
    /// no declaration unless --hunt is given.
    Status {
        /// The drive's mount point.
        #[arg(long)]
        mount: Option<PathBuf>,
        /// The drive's state folder; by default the one of the server's account in the drive's data folder.
        #[arg(long)]
        state: Option<PathBuf>,
        /// Also read the library and count the hunt's findings (needs the server, a key and the declaration).
        #[arg(long)]
        hunt: bool,
        /// A rename state folder (the helper's `--renames`): the renames in it that are not finished are counted.
        #[arg(long)]
        renames: Option<PathBuf>,
        /// Print Prometheus text instead of JSON: a series for each field that is known.
        #[arg(long)]
        prom: bool,
    },
    /// Rename a declared tag in Immich, and print the declaration as it must then read. A dry run unless --apply is
    /// given.
    Rename {
        old: String,
        new: String,
        #[arg(long)]
        apply: bool,
    },
    /// Lower the Gallery's tag and album names: rename each name that is not in lower case, and merge the twins that
    /// differ only by case into one (a tag into the lower-case one, an album into the one a phone made, which keeps
    /// the phone's link; a twin is deleted only after its pictures are in the one kept). What cannot be merged without
    /// loss (a shared or foreign album, a tag with tags below it) is listed and left. A dry run unless --apply is
    /// given; safe to run again.
    Case {
        #[arg(long)]
        apply: bool,
        /// Only this album and its case twins (repeatable); no tag is touched then.
        #[arg(long = "album", value_name = "NAME")]
        albums: Vec<String>,
    },
}

fn main() {
    cimx::logging::init();
    let cli = Cli::parse();
    if let Err(error) = run(cli) {
        eprintln!("cimx: {error:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    if let Command::Check { file } = &cli.command {
        let declaration = Declaration::read(file)?;
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "valid": true, "tags": declaration.tags() }))?);
        } else {
            print!("{}", declaration.skeleton());
        }
        return Ok(());
    }
    if let Command::Status { mount, state, hunt, renames, prom } = &cli.command {
        return status(&cli, mount.as_deref(), state.as_deref(), *hunt, renames.as_deref(), *prom);
    }
    let declarations = cli.declaration.iter().map(|file| Declaration::read(file)).collect::<Result<Vec<_>, _>>()?;
    let declaration = declarations.first().cloned().context("no declaration: give --declaration or CIMX_DECLARATION")?;
    if declarations.len() > 1 && !matches!(cli.command, Command::Keep { .. }) {
        bail!("only `keep` takes several declarations");
    }
    if let Some(other) = declarations.iter().find(|other| other.describe.neurons_per_day != declaration.describe.neurons_per_day) {
        bail!("the declarations share one daily ceiling, but they declare {} and {} units", declaration.describe.neurons_per_day, other.describe.neurons_per_day);
    }
    let client = client(cli.server.as_deref(), cli.key_file.as_deref())?;
    let runtime = tokio::runtime::Runtime::new()?;
    match cli.command {
        Command::Check { .. } | Command::Status { .. } => unreachable!("answered above"),
        Command::Describe { state, limit, preview, spread, ids, levels, apply } => {
            let endpoints = endpoints(&declaration);
            if (apply || preview) && endpoints.first().is_none() {
                bail!("no declared endpoint is configured (the hosted one needs CLOUDFLARE_ACCOUNT_ID and WORKERS_AI_TOKEN)");
            }
            let mode = if apply { cimx::describe::Mode::Apply } else if preview { cimx::describe::Mode::Preview } else { cimx::describe::Mode::Plan };
            let ids = match ids {
                Some(file) => std::fs::read_to_string(&file)
                    .with_context(|| format!("reading {}", file.display()))?
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(str::to_owned)
                    .collect(),
                None => Vec::new(),
            };
            let selection = cimx::describe::Selection { limit: if ids.is_empty() { limit } else { ids.len() }, spread, ids };
            let done = if levels {
                runtime.block_on(cimx::describe::levels_run(&client, &declaration, &state, limit, &endpoints, mode))?
            } else {
                runtime.block_on(cimx::describe::run(&client, &declaration, &state, &selection, &endpoints, mode))?
            };
            println!("{}", serde_json::to_string_pretty(&done)?);
            if !apply {
                eprintln!("{}", if preview { "preview: model calls under the meter, nothing written to the Gallery" } else { "dry run: no model call, nothing written" });
            }
        }
        Command::Names { state, files: true, apply } => {
            let planned = runtime.block_on(cimx::filenames::plan(&client, &declaration, &state))?;
            if !apply {
                for item in &planned {
                    println!("{}\t{} -> {}", item.id, item.old, item.new);
                }
                eprintln!("{} file(s) would be renamed (dry run; --apply to rename)", planned.len());
            } else {
                let done = runtime.block_on(cimx::filenames::apply(&client, &state, &planned));
                for (item, result) in &done {
                    match result {
                        Ok(new_id) => println!("{}\t{} -> {}\t{new_id}", item.id, item.old, item.new),
                        Err(error) => println!("{}\t{} -> {}\tnot renamed: {error}", item.id, item.old, item.new),
                    }
                }
                eprintln!("{} of {} renamed", done.iter().filter(|(_, result)| result.is_ok()).count(), done.len());
            }
        }
        Command::Names { state, files: false, apply } => {
            let changed = runtime.block_on(cimx::describe::recompose(&client, &declaration, &state, apply))?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&changed)?);
            } else {
                for name in &changed {
                    println!("{}\t{} -> {}", name.id, name.old.as_deref().unwrap_or("-"), name.new.as_deref().unwrap_or("-"));
                }
                eprintln!("{} name(s) {}", changed.len(), if apply { "written" } else { "would change (dry run; --apply to write)" });
            }
        }
        Command::Retire { folder } => {
            let proof = runtime.block_on(cimx::retire::prove(&client, &folder))?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&proof)?);
            } else {
                for path in &proof.missing {
                    println!("missing\t{}", path.display());
                }
                for path in &proof.trashed {
                    println!("trashed\t{}", path.display());
                }
                for (path, reason) in &proof.refused {
                    println!("refused\t{}\t{reason}", path.display());
                }
                for (path, reason) in &proof.unreadable {
                    println!("unreadable\t{}\t{reason}", path.display());
                }
                for path in &proof.not_media {
                    println!("not-media\t{}", path.display());
                }
                eprintln!(
                    "{} of {} pictures and videos kept in the Gallery; {} missing, {} only in the trash, {} refused, {} unreadable; {} other files",
                    proof.kept,
                    proof.media,
                    proof.missing.len(),
                    proof.trashed.len(),
                    proof.refused.len(),
                    proof.unreadable.len(),
                    proof.not_media.len()
                );
            }
            if !proof.complete() {
                std::process::exit(2);
            }
        }
        Command::Themes { state, apply } => {
            if declaration.themes.is_empty() {
                anyhow::bail!("the declaration names no [[themes]] level");
            }
            let library = runtime.block_on(cimx::gallery::read_library(&client, declaration.media, false))?;
            for themes in &declaration.themes {
                let proposal = runtime.block_on(cimx::themes::make(&client, &declaration, &library, &state, themes))?;
                let adopted = runtime.block_on(cimx::themes::adopt(&client, &declaration, &library, &state, themes, apply))?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&serde_json::json!({"proposal": proposal, "adopted": adopted}))?);
                    continue;
                }
                println!("# {} by {}: {} described pictures", themes.folder, themes.kind, proposal.described);
                for value in &proposal.values {
                    println!("{}	{}	{}", value.value, value.pictures, value.examples.join(" "));
                }
                print!("{}", proposal.toml());
                for (value, ids) in &adopted.tag {
                    println!("{} {value}: {} pictures", if apply { "tagged" } else { "would tag" }, ids.len());
                }
            }
        }
        Command::Stack { apply } => {
            let done = runtime.block_on(cimx::stack::run(&client, &declaration, apply))?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&done)?);
            } else {
                for stack in &done.stacks {
                    let rules: Vec<String> = stack.rules.iter().map(|rule| serde_json::to_value(rule).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()).collect();
                    println!("{}\t{}", rules.join(","), stack.members.join(" "));
                }
                eprintln!(
                    "{} stacks of {} pictures ({} calls saved, {} similarity checks){}",
                    done.stacks.len(),
                    done.pictures,
                    done.calls_saved,
                    done.similarity_checks,
                    if apply { format!("; {} made", done.made) } else { "; dry run, --apply to make them".to_owned() }
                );
            }
        }
        Command::Keep { serve, dry_run, classified, listen, idle, describe, renames, case } => {
            if !serve {
                for declaration in &declarations {
                    let done = runtime.block_on(cimx::keep::pass(&client, declaration, !dry_run, classified.as_deref()))?;
                    println!("{}", serde_json::to_string_pretty(&done)?);
                }
                return Ok(());
            }
            let listener = match (cimx::keep::socket_from_systemd(), listen) {
                (Some(socket), _) => socket,
                (None, Some(address)) => std::net::TcpListener::bind(&address).with_context(|| format!("cannot listen on {address}"))?,
                (None, None) => bail!("no socket from systemd and no --listen"),
            };
            listener.set_nonblocking(true)?;
            let describer = match describe {
                Some(state) => {
                    let endpoints = endpoints(&declaration);
                    if endpoints.first().is_none() {
                        bail!("no declared endpoint is configured (the hosted one needs CLOUDFLARE_ACCOUNT_ID and WORKERS_AI_TOKEN)");
                    }
                    std::fs::create_dir_all(&state).with_context(|| format!("cannot make {}", state.display()))?;
                    Some(std::sync::Arc::new(cimx::keep::Describer { state, endpoints }))
                }
                None => None,
            };
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener)?;
                cimx::keep::serve(listener, client.clone(), declarations.clone(), std::time::Duration::from_secs(idle), describer, renames, case).await;
                Ok::<_, anyhow::Error>(())
            })?;
        }
        Command::Apply { apply, keeper } => {
            let missing = runtime.block_on(missing_tags(&client, &declaration))?;
            let created = if apply { runtime.block_on(create_tags(&client, &missing))? } else { 0 };
            if let Some(url) = &keeper {
                for line in runtime.block_on(cimx::gallery::keeper_workflows(&client, url, apply))? {
                    eprintln!("{line}");
                }
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "missing": missing, "applied": apply, "created": created }))?);
            } else {
                let verb = if apply { "created" } else { "would create" };
                for tag in &missing {
                    println!("{verb} {tag}");
                }
                eprintln!("{} of {} declared tags missing{}", missing.len(), declaration.tags().len(), if apply { "" } else { " (dry run; --apply to create)" });
            }
        }
        Command::Name { asset_id, new_name, state, apply } => {
            if apply {
                let new_id = runtime.block_on(cimx::rename::rename(&client, &state, &asset_id, &new_name, cimx::rename::Options::default()))?;
                println!("{new_id}");
            } else {
                match runtime.block_on(cimx::rename::preflight(&client, &asset_id, &new_name))? {
                    Err(refusal) => bail!("refused: {refusal}"),
                    Ok(()) => {
                        let snapshot = runtime.block_on(cimx::rename::record(&client, &asset_id))?;
                        println!("{}", serde_json::to_string_pretty(&snapshot)?);
                        eprintln!("may be renamed; the record above is carried over (dry run; --apply to rename)");
                    }
                }
            }
        }
        Command::Hunt { state } => {
            let library = runtime.block_on(read_library(&client, declaration.media, true))?;
            let mut layout = build(&declaration, &library);
            if let Some(state) = &state {
                cimx::classify::mark(&mut layout.findings, &cimx::classify::verdicts(state), &declaration, &library);
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&layout.findings)?);
            } else {
                for finding in &layout.findings {
                    let value = serde_json::to_value(finding)?;
                    let fields = value.as_object().expect("a finding is an object");
                    let parts: Vec<String> = fields
                        .iter()
                        .filter(|(name, _)| *name != "fault")
                        .map(|(name, value)| format!("{name}={}", value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string())))
                        .collect();
                    println!("{}\t{}", fields["fault"].as_str().unwrap_or_default(), parts.join("\t"));
                }
                eprintln!("{} findings", layout.findings.len());
            }
        }
        Command::Explain { path } => {
            let library = runtime.block_on(read_library(&client, declaration.media, false))?;
            let layout = build(&declaration, &library);
            let names = Names::new(&layout, &library);
            let segments: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
            let keys = names.keys_at(&segments).with_context(|| format!("no folder {path}"))?;
            let lines = explain(&declaration, &keys);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&lines)?);
            } else {
                for line in lines {
                    println!("{line}");
                }
            }
        }
        Command::Rmdir { path, apply } => {
            let library = runtime.block_on(read_library(&client, declaration.media, false))?;
            let layout = build(&declaration, &library);
            let names = Names::new(&layout, &library);
            let segments: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
            let keys = names.keys_at(&segments).with_context(|| format!("no folder {path}"))?;
            let plan = folder_removal(&declaration, &library, &keys);
            match &plan {
                Some(plan) if cli.json => println!("{}", serde_json::to_string_pretty(plan)?),
                Some(plan) => {
                    for (tag, ids) in &plan.untag {
                        println!("untag {tag}: {} picture(s)", ids.len());
                    }
                    println!("trash: {} picture(s)", plan.trash.len());
                }
                None => println!("{path} is no tag folder: an album is deleted, its pictures stay"),
            }
            if apply {
                let state = std::env::temp_dir().join(format!("cimx-{}", std::process::id()));
                let drive = Drive::new(declaration.clone(), client.clone(), &state)?;
                runtime.block_on(drive.remove_folder(&keys)).map_err(|error| anyhow::anyhow!("{path}: {error}"))?;
                eprintln!("done");
            } else {
                eprintln!("dry run; --apply to do it");
            }
        }
        Command::Case { apply, albums: only } => {
            let (mut tags, mut albums) = runtime.block_on(cimx::case::read(&client))?;
            cimx::case::restrict(&mut tags, &mut albums, &only);
            let steps = cimx::case::plan(&tags, &albums);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&steps)?);
            } else if apply {
                for line in runtime.block_on(cimx::case::apply(&client, &steps)) {
                    println!("{line}");
                }
            } else {
                for step in &steps {
                    println!("{}", step.line());
                }
            }
            eprintln!("{} tags, {} albums read; {} steps{}", tags.len(), albums.len(), steps.len(), if apply { "" } else { " (dry run; --apply to do them)" });
        }
        Command::Rename { old, new, apply } => {
            let new = cimx::case::lower(&new);
            let renamed = declaration.renamed(&old, &new);
            renamed.validate()?;
            if renamed == declaration {
                bail!("{old} is not a declared tag");
            }
            if apply {
                let tags = runtime.block_on(client.tags())?;
                let tag = tags.iter().find(|tag| cimx::case::same(&tag.value, &old)).with_context(|| format!("Immich has no tag {old}"))?;
                let changes = immich_api::TagChanges { name: Some(new.clone()), ..immich_api::TagChanges::default() };
                runtime.block_on(client.update_tag(&tag.id, &changes))?;
                eprintln!("renamed {old} to {new} in Immich; the declaration must now read:");
            } else {
                eprintln!("dry run; --apply to rename it in Immich. The declaration would then read:");
            }
            print!("{}", renamed.to_toml());
        }
        Command::Where { asset_id } => {
            let library = runtime.block_on(read_library(&client, declaration.media, false))?;
            let layout = build(&declaration, &library);
            let names = Names::new(&layout, &library);
            let paths: Vec<String> = layout
                .paths_of(&asset_id)
                .iter()
                .map(|keys| {
                    let mut shown = names.path_of(keys);
                    shown.push(names.name_in(keys, &asset_id));
                    shown.join("/")
                })
                .collect();
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&paths)?);
            } else if paths.is_empty() {
                eprintln!("{asset_id} shows nowhere");
            } else {
                for path in paths {
                    println!("{path}");
                }
            }
        }
    }
    Ok(())
}

fn status(cli: &Cli, mount: Option<&Path>, state: Option<&Path>, hunt: bool, renames: Option<&Path>, prom: bool) -> Result<()> {
    let data = cimx::status::data_directory();
    let state = match (state, cli.server.as_deref()) {
        (Some(state), _) => state.to_path_buf(),
        (None, Some(server)) => {
            let url = Client::new(server, None, USER_AGENT)?.api_url().clone();
            data.join("cimx").join(cimx::status::account_name(url.host_str(), url.port_or_known_default()))
        }
        (None, None) => bail!("no state folder: give --state, or --server to find the account's"),
    };
    let mut report = cimx::status::local(&state, &data.join("not-uploaded"), mount, renames);
    if let Some(server) = cli.server.as_deref() {
        let runtime = tokio::runtime::Runtime::new()?;
        report.online = Some(runtime.block_on(Client::new(server, None, USER_AGENT)?.ping()).is_ok());
        if hunt {
            let declaration = Declaration::read(cli.declaration.first().context("--hunt needs the declaration")?)?;
            let library = runtime.block_on(read_library(&client(cli.server.as_deref(), cli.key_file.as_deref())?, declaration.media, true))?;
            let mut findings = build(&declaration, &library).findings;
            cimx::classify::mark(&mut findings, &cimx::classify::verdicts(&state), &declaration, &library);
            report.hunt = Some(cimx::status::hunt_counts(&findings));
            let done = cimx::describe::described(&state);
            report.describe_pictures_waiting = Some(library.pictures.keys().filter(|id| !done.contains(*id)).count());
            report.describe_units_ceiling = Some(f64::from(declaration.describe.neurons_per_day));
        }
    }
    if prom {
        print!("{}", report.prometheus());
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(())
}

/// The declared describing endpoints, the hosted one with its credential from the environment.
fn endpoints(declaration: &Declaration) -> cimx::describe::Endpoints {
    let workers = match (std::env::var("CLOUDFLARE_ACCOUNT_ID"), std::env::var("WORKERS_AI_TOKEN")) {
        (Ok(account), Ok(token)) if !account.is_empty() && !token.is_empty() => Some(cimx::describe::Provider { account, token }),
        _ => None,
    };
    cimx::describe::Endpoints { order: declaration.describe.endpoints.clone(), local: declaration.describe.local.clone(), workers }
}

fn client(server: Option<&str>, key_file: Option<&Path>) -> Result<Client> {
    let server = server.context("no server: give --server or CIMX_SERVER")?;
    let key_file = key_file.context("no API key: give --key-file or CIMX_KEY_FILE")?;
    let metadata = std::fs::metadata(key_file).with_context(|| format!("cannot read {}", key_file.display()))?;
    if metadata.permissions().mode() & 0o077 != 0 {
        bail!("{} can be read by others; make it readable by its owner only (chmod 600)", key_file.display());
    }
    let key = std::fs::read_to_string(key_file).with_context(|| format!("cannot read {}", key_file.display()))?.trim().to_owned();
    Ok(Client::new(server, Some(Credential::ApiKey(key)), USER_AGENT)?)
}

/// The names the tree shows, folder by folder, as a mount that never named anything before would give them.
struct Names {
    by_folder: HashMap<Vec<String>, HashMap<String, String>>,
    layout_folders: HashMap<Vec<String>, Vec<String>>,
}

impl Names {
    fn new(layout: &Layout, library: &Library) -> Names {
        let mut by_folder = HashMap::new();
        let mut layout_folders = HashMap::new();
        for (path, listing) in &layout.listings {
            let assets = listing.assets.iter().map(|id| library.pictures[id].asset.clone()).collect();
            let extension = ExtensionListing { folders: listing.folders.clone(), assets };
            by_folder.insert(path.clone(), extension_names(&extension, &HashMap::new()));
            layout_folders.insert(path.clone(), listing.folders.iter().map(|folder| folder.key.clone()).collect());
        }
        Names { by_folder, layout_folders }
    }

    /// The name of the entry `key` inside the folder `folder`.
    fn name_in(&self, folder: &[String], key: &str) -> String {
        self.by_folder.get(folder).and_then(|names| names.get(key)).cloned().unwrap_or_else(|| key.to_owned())
    }

    /// The names of a folder's path from the root.
    fn path_of(&self, keys: &[String]) -> Vec<String> {
        (0..keys.len()).map(|depth| self.name_in(&keys[..depth], &keys[depth])).collect()
    }

    /// The keys of the folder at these names; `None` when a name is not there.
    fn keys_at(&self, segments: &[&str]) -> Option<Vec<String>> {
        let mut keys: Vec<String> = Vec::new();
        for segment in segments {
            let child = self.layout_folders.get(&keys)?.iter().find(|key| self.name_in(&keys, key) == *segment)?.clone();
            keys.push(child);
        }
        Some(keys)
    }
}
