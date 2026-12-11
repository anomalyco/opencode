//! Lists commands reachable from the active keymap.

use crate::dialog::{DIALOG_LIST_INSET, DialogCx, DialogKeymap, Dialogs};
use crate::fuzzy;
use crate::keymap::{COMMAND_PALETTE_COMMAND, CommandView, description};
use crate::select::{Select, SelectOption, SelectProps, select};
use opentui::prelude::*;
use std::rc::Rc;

/// Runs a picked command by its id, in place of dispatching it at once.
pub type Run = Rc<dyn Fn(&str)>;

/// A palette row and what a search reads of it besides its title and category.
#[derive(Clone)]
pub struct Row {
    pub option: SelectOption<String>,
    pub suggested: bool,
    /// Slash names.
    pub names: Vec<String>,
    /// What other tools and people call it.
    pub words: &'static [&'static str],
    pub text: String,
    /// [`crate::keymap::TuiCommand::careful`].
    pub careful: bool,
}

/// The palette's rows for the commands `keymap` can reach now; a pick goes to `run` when given.
pub fn command_rows(keymap: &Rc<DialogKeymap>, run: Option<&Run>) -> Vec<Row> {
    keymap
        .commands()
        .into_iter()
        .filter(|command| command.palette && command.id != COMMAND_PALETTE_COMMAND)
        .map(|command| {
            let footer = keymap.shortcut_all(&command.id);
            let id = command.id.clone();
            let run_keymap = Rc::downgrade(keymap);
            let run = run.cloned();
            let mut row = Row::command(command, footer);
            row.option.on_select = Some(Rc::new(move |dialogs: &Dialogs| {
                dialogs.clear();
                match &run {
                    Some(run) => run(&id),
                    None => {
                        if let Some(keymap) = run_keymap.upgrade() {
                            keymap.dispatch(&id, None);
                        }
                    }
                }
            }));
            row
        })
        .collect()
}

impl Row {
    pub fn command(command: CommandView, footer: Option<String>) -> Self {
        let text = [Some(command.id.as_str()), command.description.as_deref(), description(&command.id)];
        let text = text.into_iter().flatten().collect::<Vec<_>>().join(" ");
        let search_footer = [command.group.clone(), footer.clone()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let mut option = SelectOption::new(command.title.unwrap_or_else(|| command.id.clone()), command.id);
        option.description = command.description;
        option.category = command.group;
        option.footer = footer;
        option.search_footer = Some(search_footer);
        let names = command.slash.into_iter().flat_map(|slash| std::iter::once(slash.name).chain(slash.aliases));
        let (names, words) = (names.collect(), command.words);
        Self { option, suggested: command.suggested, names, words, text, careful: command.careful }
    }
}

/// Rows searched by word. Best first, a row matches when the search
///
/// 1. is its title, or one of its names or words;
/// 2. starts one of its names, or with three letters one of its words;
/// 3. starts its title, or has only words that start a word of the title;
/// 4. has only words that start a word of anything the row says;
/// 5. is inside its title, or has its letters there in order (`fuzzy`).
///
/// Equal rows go shortest title first, then in list order. Case, accents, spaces and punctuation don't count, nor do
/// [`FILLER`] words beside others or a typed plural `s`.
///
/// A search that finds nothing is tried again with one slip of the finger allowed in each word, and one unknown word
/// among three or more. The list stays empty if that puts a [`Row::careful`] row first, under Enter.
pub struct Index {
    rows: Vec<(Keys, Row)>,
    titles: fuzzy::Targets<1>,
}

struct Keys {
    /// The title, the names, then the words, each without spaces.
    names: Vec<String>,
    title: Vec<String>,
    all: Vec<String>,
}

const FILLER: &[&str] = &["a", "an", "the", "to", "of", "in", "for", "my", "this", "all"];

impl Index {
    pub fn new(rows: Vec<Row>) -> Self {
        let titles = fuzzy::Targets::new(&rows, |row| [Some(row.option.title.as_str())]);
        let rows = rows.into_iter().map(|row| {
            let title = words(&row.option.title);
            let names = row.names.iter().map(String::as_str).chain(row.words.iter().copied());
            let names: Vec<Vec<String>> = names.map(words).collect();
            let rest = [words(&row.text), words(row.option.category.as_deref().unwrap_or_default())].concat();
            let keys = Keys {
                names: std::iter::once(&title).chain(&names).map(|name| name.concat()).collect(),
                all: [title.clone(), names.concat(), rest].concat(),
                title,
            };
            (keys, row)
        });
        Self { rows: rows.collect(), titles }
    }

    pub fn search(&self, filter: &str) -> Vec<&Row> {
        let typed = words(filter);
        let joined = typed.concat();
        let mut asked: Vec<&str> = typed.iter().map(String::as_str).filter(|word| !FILLER.contains(word)).collect();
        if asked.is_empty() {
            asked = typed.iter().map(String::as_str).collect();
        }
        let mut loose = vec![None; self.rows.len()];
        // The bar a title alone had to pass when it counted twice towards 0.7, as in the select.
        let found = fuzzy::go_prepared(filter, &self.titles, |_, score, _| score, 0.35, usize::MAX);
        found.into_iter().enumerate().for_each(|(at, index)| loose[index] = Some((5, at + 1)));
        let all_in = |text: &[String]| asked.iter().all(|typed| text.iter().any(|word| begins(word, typed)));
        let strict = self.rows.iter().zip(loose).filter_map(|((keys, row), loose)| {
            // A letter or two start too many words to beat a title.
            let named = if joined.len() > 2 { keys.names.len() } else { 1 + row.names.len() };
            let rank = match &keys.names[..] {
                _ if joined.is_empty() => loose?,
                names if names.contains(&joined) => (1, 0),
                names if names[1..named].iter().any(|name| name.starts_with(&joined)) => (2, 0),
                names if names[0].starts_with(&joined) || all_in(&keys.title) => (3, 0),
                _ if all_in(&keys.all) => (4, 0),
                names if joined.len() > 2 && names[0].contains(&joined) => (5, 0),
                _ => loose?,
            };
            Some((rank, row))
        });
        let mut found: Vec<((usize, usize), &Row)> = strict.collect();
        let guessed = found.is_empty();
        if guessed {
            let near = |text: &[String], typed: &str| text.iter().any(|word| begins(word, typed) || slip(word, typed));
            found.extend(self.rows.iter().filter_map(|(keys, row)| {
                let titled = asked.iter().filter(|typed| near(&keys.title, typed)).count();
                let unknown = asked.iter().filter(|typed| !near(&keys.all, typed)).count();
                (unknown < asked.len() && unknown <= usize::from(asked.len() > 2))
                    .then_some(((unknown, asked.len() - titled), row))
            }));
        }
        found.sort_by_key(|(rank, row)| (*rank, row.option.title.chars().count()));
        if guessed && found.first().is_some_and(|(_, row)| row.careful) {
            found.clear();
        }
        found.into_iter().map(|(_, row)| row).collect()
    }
}

fn words(text: &str) -> Vec<String> {
    let text = fuzzy::remove_accents(text).to_lowercase();
    text.split(|char: char| !char.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_owned).collect()
}

fn begins(word: &str, typed: &str) -> bool {
    if !typed.is_ascii() {
        // Scripts without spaces have words inside words.
        return word.contains(typed);
    }
    word.starts_with(typed.strip_suffix('s').filter(|one| one.len() > 2).unwrap_or(typed))
}

/// Whether `typed`, of four letters or more, is `word` with one letter wrong, missing or extra, or two swapped.
fn slip(word: &str, typed: &str) -> bool {
    let (word, typed) = (word.as_bytes(), typed.as_bytes());
    let same = word.iter().zip(typed).take_while(|(a, b)| a == b).count();
    let rest = &typed[same..];
    typed.len() > 3
        && match (&word[same..], rest) {
            ([a, b, word @ ..], [c, d, rest @ ..]) if (a, b) == (d, c) && word == rest => true,
            ([_, after @ ..], _) if after == rest => true,
            (word, [_, after @ ..]) if after == word => true,
            ([_, word @ ..], [_, rest @ ..]) => word == rest,
            _ => false,
        }
}

/// Rows a caller finds from the filter itself.
pub trait Lookup {
    /// The whole list when the filter is the caller's, such as a pasted session ID.
    fn options(&self, filter: &str) -> Option<Vec<SelectOption<String>>>;
    fn on_filter(self: Rc<Self>, filter: &str);
    /// Shown in place of `No results found`.
    fn no_match(&self) -> &'static str;
}

/// Settings and `lookup`'s rows appear only while filtering.
pub fn palette(
    cx: &Rc<DialogCx>,
    settings: Vec<Row>,
    run: Option<&Run>,
    lookup: Option<Rc<dyn Lookup>>,
) -> (View, Select<String>) {
    let commands = command_rows(&cx.keymap, run);
    let index = Index::new(commands.iter().cloned().chain(settings).collect());
    let found = lookup.clone();
    let options = Rc::new(move |filter: &str| {
        if !filter.is_empty() {
            let found = found.as_ref().and_then(|lookup| lookup.options(filter));
            return found.unwrap_or_else(|| index.search(filter).iter().map(|row| row.option.clone()).collect());
        }
        let suggested = commands.iter().filter(|row| row.suggested).map(|row| {
            let mut option = row.option.clone();
            option.value = format!("suggested:{}", option.value);
            option.category = Some("Suggested".to_owned());
            option
        });
        suggested.chain(commands.iter().map(|row| row.option.clone())).collect()
    });
    let mut props = SelectProps::dynamic("Commands", options);
    props.search_in_title = true;
    props.title_placeholder = Some("Search commands".into());
    props.flat = true;
    props.skip_filter = true;
    if let Some(lookup) = lookup {
        let (app, theme) = (cx.app.clone(), cx.theme.clone());
        props.on_filter = Some(Rc::new({
            let lookup = lookup.clone();
            move |filter: &str| lookup.clone().on_filter(filter)
        }));
        props.no_match_view = Some(Rc::new(move || {
            View::new(&app)
                .padding_x(DIALOG_LIST_INSET)
                .child(&Text::new(&app, lookup.no_match()).fg(theme.text.muted))
                .as_any()
        }));
    }
    select(cx, props)
}
