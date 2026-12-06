use super::preview::{Preview, View};
use super::snapshot::{Snapshot, SnapshotForge};
use crate::config::{Order, PullsConfig};
use crate::forge::fake::Fake;
use crate::forge::{Forge, ItemState, Kind, PrPatch, Rows, Scope};
use crate::pulls::list::List;
use crate::view::app::{Done, Effect, Paint, Screen, draw_screen};
use crate::view::design::{self, Design, Preset};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::Arc;

fn now() -> jiff::Timestamp {
    jiff::Timestamp::from_second(1_765_000_000).unwrap()
}

fn snap() -> Snapshot {
    Snapshot::bundled(now()).unwrap()
}

/// The bundled list, loaded as the preview loads it: from the snapshot's
/// forge.
fn list(snap: &Snapshot, order: Order) -> List {
    let forge = SnapshotForge::new(snap.clone());
    let config = PullsConfig {
        order,
        ..PullsConfig::default()
    };
    let (mut list, effects) = List::new(Some(snap.repo.clone()), &config);
    for effect in effects {
        if let Effect::Fetch(crate::view::app::Job::List { scope, state, kind }) = effect {
            let result = forge.list(&scope, state, kind, crate::forge::Depth::Full);
            list.done(&Done::Listing {
                scope,
                state,
                kind,
                provisional: false,
                result,
            });
        }
    }
    list
}

fn draw(screen: &dyn Screen, design: Design, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| draw_screen(f, f.area(), screen, None, Paint { now: now(), design }))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn listed(preset: Preset) -> String {
    draw(&list(&snap(), Order::NeedsYou), preset.design(), 120, 60)
}

fn row_of(shown: &str, number: u64) -> Vec<&str> {
    let lines: Vec<&str> = shown.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.ends_with(&format!("#{number}")) || l.contains(&format!("#{number} ")))
        .unwrap_or_else(|| panic!("#{number} in\n{shown}"));
    lines[at..(at + 3).min(lines.len())].to_vec()
}

#[test]
fn current_shows_every_state_in_colour_words() {
    let shown = listed(Preset::Current);
    assert!(shown.contains("review required"), "{shown}");
    assert!(shown.contains("✓ CI"), "{shown}");
    assert!(
        row_of(&shown, 15187)[0].contains("●  chore(deps)"),
        "{shown}"
    );
}

#[test]
fn exceptions_hides_review_required_and_passing_ci_but_not_what_needs_action() {
    let shown = listed(Preset::Exceptions);
    assert!(!shown.contains("review required"), "{shown}");
    assert!(!shown.contains("✓ CI"), "{shown}");
    assert!(shown.contains("✗ CI"), "failing CI stays: {shown}");
    assert!(shown.contains("changes requested"), "{shown}");
    assert!(shown.contains("conflict"), "{shown}");
    assert!(shown.contains("2 unresolved"), "{shown}");
    // A draft keeps its hollow dot; an open PR has none.
    assert!(row_of(&shown, 15190)[0].contains("○  docs:"), "{shown}");
    assert!(!row_of(&shown, 15187)[0].contains('●'), "{shown}");
}

#[test]
fn exceptions_hides_a_lone_sections_header() {
    let snap = snap();
    let flat = list(&snap, Order::NeedsYou);
    let mut only_others = snap.clone();
    if let Rows::Prs(rows) = &mut only_others.prs.rows {
        rows.iter_mut().for_each(|r| r.you = Default::default());
    }
    let others = list(&only_others, Order::NeedsYou);
    let current = draw(&others, Preset::Current.design(), 120, 40);
    let exceptions = draw(&others, Preset::Exceptions.design(), 120, 40);
    assert!(current.contains("Everything else 16"), "{current}");
    assert!(!exceptions.contains("Everything else"), "{exceptions}");
    // Several sections keep their headers.
    assert!(draw(&flat, Preset::Exceptions.design(), 120, 60).contains("Needs your review"));
}

#[test]
fn dense_draws_one_line_per_row_with_no_blank_lines_in_a_narrower_column() {
    let shown = draw(
        &list(&snap(), Order::Updated),
        Preset::Dense.design(),
        120,
        40,
    );
    let lines: Vec<&str> = shown.lines().collect();
    let first = lines
        .iter()
        .position(|l| l.contains("#15204"))
        .expect(&shown);
    // Each of the next rows is a PR's own line: number at the right, no
    // blank line and no details line between them.
    for line in &lines[first..first + 10] {
        assert!(
            line.trim_end().ends_with(|c: char| c.is_ascii_digit()),
            "{line:?} in\n{shown}"
        );
    }
    let column = (120 - 88) / 2;
    for line in &lines {
        // One char per cell: a wide one's second cell reads as a space.
        assert!(
            line.chars().count() <= column + 88,
            "{line:?} overflows the 88 column"
        );
    }
    assert!(lines[first].contains("changes requested"), "{shown}");
}

#[test]
fn minimal_draws_no_dots_and_glyph_ci() {
    let shown = listed(Preset::Minimal);
    for glyph in ['●', '○', '◆'] {
        assert!(
            !shown.lines().any(|l| l.trim_start().starts_with(glyph)
                || l.trim_start().starts_with(&format!("▌ {glyph}"))),
            "no {glyph} dots: {shown}"
        );
    }
    assert!(!shown.contains(" CI"), "{shown}");
    assert!(
        row_of(&shown, 15204)[1].trim_end().ends_with('✗'),
        "{shown}"
    );
    assert!(
        shown.contains("updated 1m"),
        "freshness at the top: {shown}"
    );
    assert_eq!(
        shown.lines().last().unwrap().trim(),
        "⏎ open · ↑↓ move · ^s send to agent · ^r refresh · ? keys",
        "a short key line: four hints, then ? keys"
    );
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn preview(home: &std::path::Path) -> Preview {
    Preview::new(
        Preset::Current,
        home.join("ui.toml"),
        View::List,
        Arc::new(snap()),
        "bundled".to_owned(),
    )
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

#[test]
fn bare_keys_are_the_screens_and_ctrl_x_leads_the_previews_own() {
    let home = tempfile::tempdir().unwrap();
    let mut p = preview(home.path());
    assert_eq!(p.design(), Preset::Current.design());
    // Digits type into the filter, Tab and 1-5 pick the page's tabs.
    for code in [
        KeyCode::Char('2'),
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Down,
    ] {
        assert!(p.key(key(code)).is_none(), "{code:?} is the screen's");
    }
    assert_eq!(p.design(), Preset::Current.design());
    // Shown in a narrow pane too, where the line's end is cut.
    assert!(
        p.line(40).to_string().contains("^x preview keys"),
        "{}",
        p.line(40)
    );

    assert!(p.key(ctrl('x')).is_some_and(|e| e.is_empty()));
    assert!(
        p.line(200).to_string().contains("1-4 preset"),
        "{}",
        p.line(200)
    );
    // Armed, it stays so: presets and screens one after another.
    for (c, preset) in ['1', '2', '3', '4'].into_iter().zip(Preset::ALL) {
        assert!(p.key(key(KeyCode::Char(c))).is_some_and(|e| e.is_empty()));
        assert_eq!(p.design(), preset.design());
        assert!(p.line(200).to_string().contains(preset.name()));
    }
    let kinds = |effects: Vec<Effect>| -> Vec<&'static str> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Replace(_) => Some("replace"),
                Effect::Push(_) => Some("push"),
                Effect::Open(_) => Some("open"),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        kinds(p.key(key(KeyCode::Tab)).unwrap()),
        ["replace", "push"]
    );
    assert!(p.line(200).to_string().contains("page"));
    assert_eq!(
        kinds(p.key(key(KeyCode::Tab)).unwrap()),
        ["replace", "push", "open"]
    );
    assert_eq!(kinds(p.key(key(KeyCode::Tab)).unwrap()), ["replace"]);
    assert_eq!(
        kinds(p.key(key(KeyCode::BackTab)).unwrap()),
        ["replace", "push", "open"]
    );
    // Esc puts it away; so does any other key, which goes on to the screen.
    assert!(p.key(key(KeyCode::Esc)).is_some_and(|e| e.is_empty()));
    assert!(p.key(key(KeyCode::Char('1'))).is_none());
    assert!(p.key(ctrl('x')).is_some());
    assert!(p.key(key(KeyCode::Char('j'))).is_none());
    assert!(p.key(key(KeyCode::Char('1'))).is_none());
    assert!(p.line(200).to_string().contains("^x preview keys"));
}

/// Writes `text` to `path` with a modified time `secs` past the epoch, so
/// each write reads as a change however fast they come.
fn save(path: &std::path::Path, text: &str, secs: u64) {
    std::fs::write(path, text).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn ui_toml_overrides_the_preset_and_a_bad_one_keeps_the_last_good_look() {
    let home = tempfile::tempdir().unwrap();
    let ui = home.path().join("ui.toml");
    save(&ui, "rows = \"one-line\"\nwidth = 120\n", 1000);
    let mut p = preview(home.path());
    let want = Design {
        rows: design::Rows::OneLine,
        width: 120,
        ..Preset::Current.design()
    };
    assert_eq!(p.design(), want);
    // A preset key keeps the overrides.
    p.key(ctrl('x'));
    p.key(key(KeyCode::Char('2')));
    assert_eq!(p.design().rows, design::Rows::OneLine);
    assert_eq!(p.design().colour, Preset::Minimal.design().colour);
    p.key(key(KeyCode::Char('1')));
    p.key(key(KeyCode::Esc));

    save(&ui, "rows = \"three-line\"\n", 1001);
    p.poll();
    assert_eq!(p.design(), want, "keeps the last good look");
    let line = p.line(300).to_string();
    assert!(
        line.contains("three-line")
            && line.contains("kept the last good look")
            && line.contains("^x preview keys"),
        "{line}"
    );

    save(&ui, "width = [\n", 1002);
    p.poll();
    assert!(p.line(300).to_string().contains("line "), "{}", p.line(300));
    assert_eq!(p.design(), want);

    save(&ui, "wdith = 90\n", 1003);
    p.poll();
    assert!(p.line(300).to_string().contains("wdith"), "{}", p.line(300));

    save(&ui, "width = 10\n", 1004);
    p.poll();
    assert!(
        p.line(300).to_string().contains("width 10"),
        "{}",
        p.line(300)
    );

    save(&ui, "preset = \"dense\"\ngap = true\n", 1005);
    p.poll();
    assert_eq!(
        p.design(),
        Design {
            gap: true,
            ..Preset::Dense.design()
        }
    );
    assert!(!p.line(300).to_string().contains("kept"));

    std::fs::remove_file(&ui).unwrap();
    p.poll();
    assert_eq!(p.design(), Preset::Dense.design(), "no file, no overrides");
}

#[test]
fn print_config_names_the_preset_and_reads_back_as_it() {
    for preset in Preset::ALL {
        let text = design::print_config(preset);
        let (named, overrides) = design::read_ui(&text).unwrap();
        assert_eq!(named, Some(preset));
        assert!(overrides.is_empty(), "every key is commented out");
        // Uncommented, every key reads back to the preset's value.
        let all = text.replace("\n# ", "\n");
        let all: String = all
            .lines()
            .filter(|l| l.contains(" = "))
            .collect::<Vec<_>>()
            .join("\n");
        let (_, overrides) = design::read_ui(&all).unwrap();
        assert_eq!(overrides.len(), 14, "{all}");
        assert_eq!(
            Design::over(Preset::Current.design(), overrides),
            Ok(preset.design())
        );
    }
}

#[test]
fn the_snapshot_forge_answers_from_the_snapshot_and_refuses_writes() {
    let snap = snap();
    let forge = SnapshotForge::new(snap.clone());
    let scope = Scope::Repo(snap.repo.clone());
    let prs = forge
        .list(
            &scope,
            ItemState::Open,
            Kind::Prs,
            crate::forge::Depth::Quick,
        )
        .unwrap();
    assert_eq!(prs.len(), 16);
    let mut other = snap.item().clone();
    other.number = 15204;
    let (page, _) = forge.detail(&other).unwrap();
    assert_eq!(
        page.title,
        "feat(pr): show the merge queue position in `gh pr status`"
    );
    assert!(page.body.contains("<details>"));
    let patch = forge.diff(&other).unwrap();
    let diff = crate::diff::patch::parse(&patch).unwrap();
    assert_eq!(diff.files.len(), 2);
    let id = diff.files[0].new_id.clone().unwrap();
    let blobs = forge.blobs(&snap.repo, &[id.as_str()], 1 << 20).unwrap();
    assert!(
        blobs[0]
            .as_ref()
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .contains("emptyBranchError")
    );
    let refused = forge.act(&other, &crate::forge::Action::Comment { body: "x".into() });
    assert!(refused.is_err());
}

/// A forge that answers `record` with the bundled snapshot's PRs, page,
/// diff and files.
fn recordable(bundled: &Snapshot) -> Fake {
    let diff = crate::diff::patch::parse(&bundled.patch).unwrap();
    Fake {
        listing: Some(bundled.prs.clone()),
        detail: Some(bundled.page.clone()),
        patch: Some(PrPatch {
            diff: bundled.patch.clone(),
            head: SnapshotForge::new(bundled.clone())
                .head(bundled.item())
                .unwrap(),
        }),
        blobs: diff
            .files
            .iter()
            .flat_map(|f| [f.old_id.clone().unwrap(), f.new_id.clone().unwrap()])
            .map(|id| {
                let text = bundled.blobs[&id].clone().unwrap();
                (id, text)
            })
            .collect(),
        ..Fake::default()
    }
}

#[test]
fn record_reads_the_repo_and_saves_it_only_under_the_cache_dir_kept_private() {
    use std::os::unix::fs::PermissionsExt;
    let bundled = snap();
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("cache");
    let fake = recordable(&bundled);
    let recorded = Snapshot::record(&fake, &bundled.repo).unwrap();
    let path = recorded.save(&cache).unwrap();
    assert!(
        path.starts_with(cache.join("preview")),
        "{}",
        path.display()
    );
    for folder in [cache.clone(), cache.join("preview")] {
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{}", folder.display());
    }
    let written: Vec<_> = walk(home.path());
    assert_eq!(
        written,
        std::slice::from_ref(&path),
        "nothing else is written"
    );
    let loaded = Snapshot::load(&path).unwrap();
    assert_eq!(loaded.prs.len(), 16);
    assert_eq!(loaded.blobs, bundled.blobs);
    assert_eq!(loaded.page.title, bundled.page.title);
}

/// Each job's steps are a REST call, so `record` asks for the failed
/// jobs', which the preview opens on, and a few more, not every job's.
#[test]
fn record_asks_for_the_failed_jobs_steps_and_a_few_more() {
    use crate::forge::{CheckJob, Outcome};
    let bundled = snap();
    let mut checks = bundled.checks.clone();
    let mut many = checks[0].clone();
    many.jobs = (1..=7)
        .map(|i| CheckJob {
            id: Some(900 + i),
            name: format!("job {i}"),
            outcome: if i == 7 {
                Outcome::Failed
            } else {
                Outcome::Passed
            },
            ..many.jobs[0].clone()
        })
        .collect();
    checks.push(many);
    let failed: Vec<u64> = checks
        .iter()
        .flat_map(|g| &g.jobs)
        .filter(|j| j.outcome == Outcome::Failed)
        .filter_map(|j| j.id)
        .collect();
    assert_eq!(failed.len(), 2, "govulncheck and job 7");
    let fake = Fake {
        checks: checks.into(),
        runs: std::sync::Mutex::new(bundled.runs.clone().into_iter().collect()),
        ..recordable(&bundled)
    };
    let recorded = Snapshot::record(&fake, &bundled.repo).unwrap();
    let asked: Vec<u64> = fake
        .runs_asked
        .lock()
        .unwrap()
        .iter()
        .map(|a| a.0)
        .collect();
    assert_eq!(asked.len(), 5, "{asked:?}");
    assert_eq!(asked[..2], failed, "the failed jobs first");
    assert!(recorded.runs.contains_key(&failed[0]));
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// Prints each preset's list, page and diff: `cargo test dev::tests::show -- --ignored --nocapture`.
#[test]
#[ignore]
fn show() {
    for preset in Preset::ALL {
        println!(
            "===== {}\n{}",
            preset.name(),
            draw(&list(&snap(), Order::NeedsYou), preset.design(), 120, 44)
        );
    }
}

#[test]
fn the_scratch_folder_is_private_named_anew_and_gone_after_a_panic() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let first = super::scratch(temp.path()).unwrap();
    let second = super::scratch(temp.path()).unwrap();
    assert_ne!(first.path(), second.path());
    let name = first.path().file_name().unwrap().to_string_lossy();
    assert!(name.starts_with("hemlock-preview-"), "{name}");
    let mode = std::fs::metadata(first.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    let path = std::sync::Mutex::new(None);
    let crashed = std::panic::catch_unwind(|| {
        let scratch = super::scratch(temp.path()).unwrap();
        std::fs::write(scratch.path().join("page.json"), "{}").unwrap();
        *path.lock().unwrap() = Some(scratch.path().to_owned());
        panic!("the viewer hit a bug");
    });
    assert!(crashed.is_err());
    let path = path.into_inner().unwrap().unwrap();
    assert!(!path.exists(), "{} is left", path.display());
}

#[test]
fn a_killed_previews_scratch_folder_goes_once_a_day_old_and_nothing_else_does() {
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("hemlock-preview-killed");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("page.json"), "{}").unwrap();
    let other = temp.path().join("someone-else");
    std::fs::create_dir(&other).unwrap();
    let target = temp.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep"), "").unwrap();
    std::os::unix::fs::symlink(&target, temp.path().join("hemlock-preview-link")).unwrap();
    let hour = std::time::Duration::from_secs(60 * 60);

    super::prune_scratch(temp.path(), std::time::SystemTime::now() + 23 * hour);
    assert!(old.exists(), "a running preview's folder stays");

    super::prune_scratch(temp.path(), std::time::SystemTime::now() + 25 * hour);
    assert!(!old.exists());
    assert!(other.exists());
    assert!(temp.path().join("hemlock-preview-link").exists());
    assert!(target.join("keep").exists());
}

#[test]
fn a_preview_open_for_days_keeps_its_scratch_folder() {
    let temp = tempfile::tempdir().unwrap();
    let live = temp.path().join("hemlock-preview-live");
    std::fs::create_dir(&live).unwrap();
    std::fs::write(live.join(super::OWNER_FILE), std::process::id().to_string()).unwrap();
    let days = std::time::Duration::from_secs(3 * 24 * 60 * 60);
    super::prune_scratch(temp.path(), std::time::SystemTime::now() + days);
    assert!(live.exists(), "its preview still runs");
    std::fs::write(live.join(super::OWNER_FILE), "not a pid").unwrap();
    super::prune_scratch(temp.path(), std::time::SystemTime::now() + days);
    assert!(!live.exists(), "no running owner");
}

#[test]
fn a_ui_toml_saved_twice_in_one_mtime_tick_reloads_when_its_length_changed() {
    let home = tempfile::tempdir().unwrap();
    let ui = home.path().join("ui.toml");
    save(&ui, "width = 90\n", 2000);
    let mut p = preview(home.path());
    assert_eq!(p.design().width, 90);
    save(&ui, "width = 100\n", 2000);
    p.poll();
    assert_eq!(p.design().width, 100);
}

#[test]
fn a_ui_toml_that_isnt_a_file_is_an_error_and_is_never_opened() {
    let home = tempfile::tempdir().unwrap();
    let ui = home.path().join("ui.toml");
    let path = std::ffi::CString::new(ui.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    // Opening a FIFO with no writer blocks, so the preview runs apart.
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = home.path().to_owned();
    crate::panics::spawn(
        move || {
            let p = preview(&dir);
            let _ = tx.send((p.design(), p.line(300).to_string()));
        },
        |_| {},
    );
    let (design, line) = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the preview started without blocking on the FIFO");
    assert_eq!(design, Preset::Current.design());
    assert!(line.contains("ui.toml: not a regular file"), "{line}");
}
