//! `chatkeep claude connectors` and `chatkeep claude plugins` in a terminal.

use anyhow::{Result, bail};
use std::path::Path;

use super::args::{
    ConnectorLocalArgs, ConnectorsAction, ConnectorsArgs, PluginsAction, PluginsArgs, TodoArgs,
};
use super::tool::ClaudeCli;
use super::{People, plugins, render, servers, todo};
use crate::claude::Runtime;
use crate::cli::Outcome;
use crate::engine::Report;
use crate::ui::{self, Theme, validation};

fn text(text: String) -> Outcome {
    Outcome::Text { text, note: None }
}

fn finished(rt: &Runtime, title: &'static str, report: Report) -> Outcome {
    Outcome::Finished {
        dry_run: rt.dry_run,
        title,
        report,
    }
}

/// The `claude` command for a run that changes something: the one the overview found and
/// the preview showed, never another. A dry run needs none.
pub fn cli_for(rt: &Runtime, nothing: bool, found: Option<&Path>) -> Result<Option<ClaudeCli>> {
    if rt.dry_run || nothing {
        return Ok(None);
    }
    match found {
        Some(bin) => Ok(Some(ClaudeCli::at(bin.to_path_buf(), &rt.layout))),
        None => ClaudeCli::locate(&rt.layout).map(Some),
    }
}

/// Show the plan, the program that would carry it out, and its warnings, and ask. `-y`
/// answers; a dry run shows the program and does not ask.
fn confirm(
    rt: &Runtime,
    cli: Option<&Path>,
    title: &str,
    rows: &[Vec<String>],
    warnings: &[String],
    question: &str,
) -> Result<()> {
    if !rt.quiet {
        match cli {
            Some(bin) => ui::info(&format!("The claude that runs it: {}", bin.display())),
            None => ui::info("The claude command was not found; a real run needs it."),
        }
    }
    if rt.dry_run {
        return Ok(());
    }
    if !rt.yes && !rt.quiet {
        print!(
            "{}",
            validation(Theme::stdout(), title, &["what", "how"], rows, warnings)
        );
    }
    if !ui::confirm(question, rt.yes, rt.interactive)? {
        bail!("aborted");
    }
    Ok(())
}

/// The accounts of `people` that `--account` names, or all of them.
pub fn todo_members(people: &People, args: &TodoArgs) -> Result<Option<Vec<String>>> {
    match &args.account {
        Some(spec) => Ok(Some(
            people
                .matching(spec)?
                .into_iter()
                .map(|member| member.id())
                .collect(),
        )),
        None => Ok(None),
    }
}

pub fn only(accounts: Vec<todo::AccountTodo>, wanted: Option<&[String]>) -> Vec<todo::AccountTodo> {
    match wanted {
        Some(ids) => accounts
            .into_iter()
            .filter(|account| ids.contains(&account.member.id()))
            .collect(),
        None => accounts,
    }
}

fn pick(rt: &Runtime, prompt: &str, names: &[String], none: &str) -> Result<String> {
    if names.is_empty() {
        bail!("{none}");
    }
    let labels: Vec<&str> = names.iter().map(String::as_str).collect();
    Ok(names[ui::select(prompt, &labels, rt.interactive)?].clone())
}

pub fn connectors(rt: &Runtime, args: ConnectorsArgs) -> Result<Outcome> {
    let overview = servers::Overview::load(rt)?;
    match args.action() {
        ConnectorsAction::Ls => Ok(text(render::connectors(
            Theme::stdout(),
            &overview,
            ui::table_width(),
        ))),
        ConnectorsAction::Todo(args) => {
            let wanted = todo_members(&overview.people, &args)?;
            let accounts = only(
                todo::build(&overview.people, Some(&overview), None),
                wanted.as_deref(),
            );
            Ok(text(render::todo(
                Theme::stdout(),
                &accounts,
                &overview.unknown(),
                &overview.people,
            )))
        }
        ConnectorsAction::MakeLocal(mut args) => {
            if args.connector.is_none() {
                let names: Vec<String> = overview
                    .rows
                    .iter()
                    .filter(|row| row.blocked().is_none())
                    .map(|row| row.name.clone())
                    .collect();
                args.connector = Some(pick(
                    rt,
                    "Make which connector local?",
                    &names,
                    "no connector is left to make local",
                )?);
            }
            make_connector_local(rt, &overview, &args)
        }
        ConnectorsAction::RemoveLocal(args) => {
            let name = match args.name {
                Some(name) => name,
                None => {
                    let names: Vec<String> = overview
                        .rows
                        .iter()
                        .filter_map(|row| row.in_claude_code())
                        .map(|server| server.name.clone())
                        .collect();
                    pick(
                        rt,
                        "Remove which local server?",
                        &names,
                        "Claude Code has no local server to remove",
                    )?
                }
            };
            let plan = servers::plan_remove_local(&overview, &name)?;
            confirm(
                rt,
                overview.cli.as_deref(),
                "Remove local connector",
                &[vec![plan.local_name.clone(), plan.command.clone()]],
                &plan.report.warnings,
                &format!(
                    "Remove {} for every account on this machine?",
                    plan.local_name
                ),
            )?;
            let cli = cli_for(rt, plan.nothing, overview.cli.as_deref())?;
            let report = servers::apply(rt, cli.as_ref(), &plan)?;
            Ok(finished(rt, plan.title, report))
        }
    }
}

fn make_connector_local(
    rt: &Runtime,
    overview: &servers::Overview,
    args: &ConnectorLocalArgs,
) -> Result<Outcome> {
    let plan = servers::plan_make_local(overview, args)?;
    if !plan.nothing {
        confirm(
            rt,
            overview.cli.as_deref(),
            "Make connector local",
            &[vec![plan.local_name.clone(), plan.command.clone()]],
            &plan.report.warnings,
            &format!(
                "Make {} local for every account on this machine?",
                plan.local_name
            ),
        )?;
    }
    let cli = cli_for(rt, plan.nothing, overview.cli.as_deref())?;
    let report = servers::apply(rt, cli.as_ref(), &plan)?;
    if let (false, false, Some(next)) = (rt.dry_run || plan.nothing, rt.quiet, &plan.next_step) {
        ui::hint(next);
    }
    Ok(finished(rt, plan.title, report))
}

pub fn plugins(rt: &Runtime, args: PluginsArgs) -> Result<Outcome> {
    let overview = plugins::Overview::load(rt)?;
    match args.action() {
        PluginsAction::Ls => Ok(text(render::plugins(
            Theme::stdout(),
            &overview,
            ui::table_width(),
        ))),
        PluginsAction::Todo(args) => {
            let wanted = todo_members(&overview.people, &args)?;
            let accounts = only(
                todo::build(&overview.people, None, Some(&overview)),
                wanted.as_deref(),
            );
            Ok(text(render::todo(
                Theme::stdout(),
                &accounts,
                &overview.unknown(),
                &overview.people,
            )))
        }
        PluginsAction::MakeLocal(args) => {
            let name = match args.name {
                Some(name) => name,
                None => {
                    let names: Vec<String> = overview
                        .rows
                        .iter()
                        .filter(|row| row.blocked().is_none())
                        .map(|row| row.key.clone())
                        .collect();
                    pick(
                        rt,
                        "Make which plugin local?",
                        &names,
                        "no plugin is left to make local",
                    )?
                }
            };
            let plan = plugins::plan_make_local(rt, &overview, &name, args.from)?;
            run_plugin_plan(
                rt,
                overview.cli.as_deref(),
                &plan,
                &format!("Install {} for every account on this machine?", plan.plugin),
            )
        }
        PluginsAction::RemoveLocal(args) => {
            let name = match args.name {
                Some(name) => name,
                None => {
                    let names: Vec<String> = overview
                        .rows
                        .iter()
                        .filter_map(|row| row.local.as_ref())
                        .map(|local| local.id.clone())
                        .collect();
                    pick(
                        rt,
                        "Remove which local plugin?",
                        &names,
                        "Claude Code has no local plugin to remove",
                    )?
                }
            };
            let plan = plugins::plan_remove_local(rt, &overview, &name)?;
            run_plugin_plan(
                rt,
                overview.cli.as_deref(),
                &plan,
                &format!(
                    "Uninstall {} for every account on this machine?",
                    plan.plugin
                ),
            )
        }
    }
}

fn run_plugin_plan(
    rt: &Runtime,
    cli: Option<&Path>,
    plan: &plugins::Plan,
    question: &str,
) -> Result<Outcome> {
    if !plan.nothing {
        let rows: Vec<Vec<String>> = plan
            .commands
            .iter()
            .map(|command| vec![plan.plugin.clone(), command.clone()])
            .collect();
        confirm(rt, cli, plan.title, &rows, &plan.report.warnings, question)?;
    }
    let cli = cli_for(rt, plan.nothing, cli)?;
    let report = plugins::apply(rt, cli.as_ref(), plan)?;
    Ok(finished(rt, plan.title, report))
}
