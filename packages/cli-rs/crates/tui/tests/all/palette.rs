//! The palette's search over every command and setting the client declares.

use opencode_tui::dialogs::settings;
use opencode_ui::keymap::{CommandView, TuiCommand};
use opencode_ui::palette::{Index, Row};
use opentui::keymap::{CommandQuery, Condition, Visibility};

use crate::support::WAIT;

fn rows() -> Vec<Row> {
    let kit = crate::terminal::mount(true, None);
    assert!(
        kit.app.wait_until(WAIT, || kit.tui.keymap.commands().iter().any(|command| command.id == "session.terminal"))
    );
    let commands = kit.tui.keymap.keymap().commands(&CommandQuery::visibility(Visibility::Registered));
    let commands = commands.iter().filter_map(|command| {
        let TuiCommand { title, description, group, palette, slash, words, careful, .. } = command.data_as()?;
        let view = CommandView {
            id: command.name.clone(),
            title: title.clone(),
            description: description.clone(),
            group: group.clone(),
            enabled: true,
            palette: true,
            slash: slash.clone(),
            words,
            careful: *careful,
            suggested: false,
        };
        (!matches!(palette, Condition::Never)).then(|| Row::command(view, None))
    });
    commands.chain(settings::palette_rows(&kit.tui)).collect()
}

fn names(row: &Row) -> impl Iterator<Item = &str> {
    row.names.iter().map(String::as_str).chain(row.words.iter().copied())
}

/// Two rows may share a title, or one's title be another's name; a name itself belongs to one row.
#[test]
fn a_title_slash_name_or_word_puts_its_row_first() {
    let rows = rows();
    let index = Index::new(rows.clone());
    for row in &rows {
        for name in names(row).chain([row.option.title.as_str()]) {
            let first = index.search(name)[0];
            assert!(first.option.title.eq_ignore_ascii_case(name) || names(first).any(|other| other == name), "{name}");
            assert!(rows.iter().filter(|row| names(row).any(|other| other == name)).count() < 2, "{name}");
        }
    }
}

#[test]
fn swapped_letters_find_the_row_unless_it_is_careful() {
    let rows = rows();
    let index = Index::new(rows.clone());
    for row in &rows {
        let title = row.option.title.to_lowercase();
        for word in title.split(' ').filter(|word| word.len() > 3 && word.chars().all(char::is_alphabetic)) {
            let mut slipped: Vec<char> = word.chars().collect();
            slipped.swap(1, 2);
            let typed = title.replace(word, &String::from_iter(&slipped));
            let found = index.search(&typed).iter().any(|found| found.option.title == row.option.title);
            assert!(found != (row.careful && typed != title), "{typed}");
        }
    }
}
