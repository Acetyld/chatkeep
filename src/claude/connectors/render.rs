//! The text output of `chatkeep claude connectors` and `chatkeep claude plugins`.

use comfy_table::{Attribute, Color};
use std::collections::BTreeMap;
use std::time::SystemTime;

use super::todo::AccountTodo;
use super::{People, age, plugins, servers};
use crate::ui::{self, Align, Sheet, Theme};

/// `3 of 7`: how many of the accounts whose list is known have the row.
fn share(have: usize, known: usize) -> String {
    if known == 0 {
        "-".to_string()
    } else {
        format!("{have} of {known}")
    }
}

/// Lines under an overview: how old the account lists are, and which accounts have none.
fn footnotes(
    theme: Theme,
    people: &People,
    seen_at: &BTreeMap<String, Option<SystemTime>>,
    unknown: &[String],
    what: &str,
) -> String {
    let mut out = String::new();
    if let Some(oldest) = seen_at.values().flatten().min() {
        out.push_str(&ui::hint_line(
            theme,
            &format!(
                "accounts: what the app last saved on this machine; the oldest list is from {}",
                age(*oldest)
            ),
        ));
        out.push('\n');
    }
    if !unknown.is_empty() {
        out.push_str(&ui::info_line(
            theme,
            &format!(
                "No {what} list was found for: {}.",
                people.labels(unknown).join(", ")
            ),
        ));
        out.push('\n');
    }
    out
}

pub fn connectors(theme: Theme, overview: &servers::Overview, width: Option<usize>) -> String {
    let heading = ui::section_line(theme, "Connectors");
    if overview.rows.is_empty() {
        return format!(
            "{heading}\n{}\n",
            ui::info_line(
                theme,
                "No connector or local server was found on this machine."
            )
        );
    }
    let known = overview.seen_at.len();
    let mut sheet = Sheet::new(
        theme,
        &[
            ("connector", Align::Left),
            ("address", Align::Left),
            ("local", Align::Left),
            ("accounts", Align::Right),
            ("missing in", Align::Left),
        ],
    )
    .flex(4)
    .optional(&[1])
    .at(width);
    for row in &overview.rows {
        let local = match (row.built_in, row.local.as_slice()) {
            (true, _) => theme.cell("comes with the account", None, &[Attribute::Dim]),
            (false, []) => theme.cell("no", None, &[Attribute::Dim]),
            (false, servers) => theme.cell(
                servers
                    .iter()
                    .map(|server| format!("{} ({})", server.name, server.source.label()))
                    .collect::<Vec<_>>()
                    .join(", "),
                Some(Color::Green),
                &[],
            ),
        };
        sheet.row(vec![
            theme.cell(&row.name, None, &[Attribute::Bold]),
            theme.cell(
                row.address
                    .as_ref()
                    .map(|address| address.shown.as_str())
                    .unwrap_or("-"),
                None,
                &[Attribute::Dim],
            ),
            local,
            theme.cell(
                if row.accounts.is_empty() {
                    "-".to_string()
                } else {
                    share(row.accounts.len(), known)
                },
                Some(Color::Cyan),
                &[],
            ),
            theme.cell(
                overview.people.labels(&row.missing_in).join(", "),
                Some(Color::Yellow),
                &[],
            ),
        ]);
    }
    let mut out = format!("{heading}\n{sheet}\n");
    out.push_str(&footnotes(
        theme,
        &overview.people,
        &overview.seen_at,
        &overview.unknown(),
        "connector",
    ));
    out.push_str(&ui::hint_line(
        theme,
        "Make one local for every account: chatkeep claude connectors make-local NAME",
    ));
    out.push('\n');
    out
}

pub fn plugins(theme: Theme, overview: &plugins::Overview, width: Option<usize>) -> String {
    let heading = ui::section_line(theme, "Plugins");
    let mut out = if overview.rows.is_empty() {
        format!(
            "{heading}\n{}\n",
            ui::info_line(
                theme,
                "No account plugin or local plugin was found on this machine."
            )
        )
    } else {
        let known = overview.seen_at.len();
        let mut sheet = Sheet::new(
            theme,
            &[
                ("plugin", Align::Left),
                ("from", Align::Left),
                ("local", Align::Left),
                ("accounts", Align::Right),
                ("missing in", Align::Left),
            ],
        )
        .flex(4)
        .optional(&[1])
        .at(width);
        for row in &overview.rows {
            let local = match &row.local {
                Some(local) if local.enabled => theme.cell(&local.id, Some(Color::Green), &[]),
                Some(local) => theme.cell(
                    format!("{} (switched off)", local.id),
                    Some(Color::Yellow),
                    &[],
                ),
                None => theme.cell("no", None, &[Attribute::Dim]),
            };
            sheet.row(vec![
                theme.cell(row.title(), None, &[Attribute::Bold]),
                theme.cell(
                    row.marketplace.as_deref().unwrap_or("-"),
                    None,
                    &[Attribute::Dim],
                ),
                local,
                theme.cell(
                    if row.accounts.is_empty() {
                        "-".to_string()
                    } else {
                        share(row.accounts.len(), known)
                    },
                    Some(Color::Cyan),
                    &[],
                ),
                theme.cell(
                    overview.people.labels(&row.missing_in).join(", "),
                    Some(Color::Yellow),
                    &[],
                ),
            ]);
        }
        format!("{heading}\n{sheet}\n")
    };
    out.push_str(&footnotes(
        theme,
        &overview.people,
        &overview.seen_at,
        &overview.unknown(),
        "plugin",
    ));
    let own: usize = overview.skills.iter().map(|skills| skills.own.len()).sum();
    out.push_str(&ui::hint_line(
        theme,
        &format!(
            "skills: {} local in ~/.claude/skills for every account; {} of your own in the accounts",
            overview.local_skills, own
        ),
    ));
    out.push('\n');
    out.push_str(&ui::hint_line(
        theme,
        "Install one for every account: chatkeep claude plugins make-local NAME",
    ));
    out.push('\n');
    out
}

pub fn todo(theme: Theme, accounts: &[AccountTodo], unknown: &[String], people: &People) -> String {
    let mut out = format!("{}\n", ui::section_line(theme, "To do in Claude"));
    let open: Vec<&AccountTodo> = accounts
        .iter()
        .filter(|account| !account.items.is_empty())
        .collect();
    if open.is_empty() {
        out.push_str(&ui::ok_line(
            theme,
            "Nothing to add or remove in any account.",
        ));
        out.push('\n');
    }
    for account in open {
        let state = if account.signed_in {
            " (signed in in the app)"
        } else {
            " (sign in to this account first)"
        };
        out.push_str(&format!(
            "\n{}{}\n",
            theme.bold(&account.label),
            theme.dim(state)
        ));
        for item in &account.items {
            out.push_str(&format!(
                "  {} {} {}\n",
                theme.caution(item.action.word()),
                item.kind.word(),
                theme.bold(&item.name)
            ));
            if let Some(url) = &item.url {
                let note = if item.url_masked {
                    " (part hidden: it may hold a secret)"
                } else {
                    ""
                };
                out.push_str(&format!("      address  {url}{}\n", theme.dim(note)));
            }
            out.push_str(&format!("      why      {}\n", item.reason));
            out.push_str(&format!("      where    {}\n", item.steps));
            out.push_str(&format!("      open     {}\n", theme.path(&item.web_url)));
            out.push_str(&format!("      in app   {}\n", theme.path(&item.app_url)));
        }
    }
    if !unknown.is_empty() {
        out.push('\n');
        out.push_str(&ui::info_line(
            theme,
            &format!(
                "Not checked, no list was found for: {}.",
                people.labels(unknown).join(", ")
            ),
        ));
        out.push('\n');
    }
    out
}
