// SPDX-License-Identifier: GPL-3.0-only

//! Rules for new mail: the page in Settings, where they are written,
//! changed and run on the inbox.

use mail_core::models::{Rule, RuleField, RuleId};

use super::settings_page::SettingsTab;
use super::*;

#[derive(Debug, Clone)]
pub enum RuleMsg {
    New,
    /// A rule for mail like this message's sender's.
    FromMessage(MessageId),
    Edit(RuleId),
    Delete(RuleId),
    /// The editor's fields: by place in their lists.
    Account(usize),
    Field(usize),
    Text(String),
    Folder(usize),
    /// The name of the folder to make.
    NewFolder(String),
    MarkRead(bool),
    Star(bool),
    Save,
    /// Closes the editor, or takes back "Run on inbox".
    Cancel,
    /// The rules are saved, here and where a server takes them.
    Saved(Result<(), String>),
    /// The same for a rule with a new folder, or why there is none.
    SavedWithFolder(Result<(), String>),
    /// Counts what the rule would change in the inbox, and asks.
    AskRun(RuleId),
    Run,
}

/// The rule being written, and what its lists show.
#[derive(Debug)]
pub struct RuleEditor {
    rule: Rule,
    accounts: Vec<String>,
    fields: Vec<String>,
    /// Where to move the mail; the first leaves it in the inbox, the last
    /// makes a new folder.
    folders: Vec<String>,
    folder_ids: Vec<FolderId>,
    /// The name of the folder to make when the rule is saved.
    new_folder: Option<String>,
    /// The new folder is being made: nothing changes until it is there.
    saving: bool,
}

impl RuleEditor {
    /// Whether the rule can be saved as it is.
    fn ready(&self) -> bool {
        !self.saving
            && match &self.new_folder {
                Some(name) => !name.trim().is_empty() && !self.rule.text.trim().is_empty(),
                None => self.rule.works(),
            }
    }

    /// Takes entry `i` of the folder list.
    fn pick_folder(&mut self, i: usize) {
        let new = i > self.folder_ids.len();
        self.rule.folder = i
            .checked_sub(1)
            .and_then(|i| self.folder_ids.get(i).copied());
        self.rule.moves = i > 0;
        self.new_folder = new.then(|| self.new_folder.take().unwrap_or_default());
    }

    /// The entry of the folder list that is chosen.
    fn picked_folder(&self) -> Option<usize> {
        if self.new_folder.is_some() {
            return Some(self.folder_ids.len() + 1);
        }
        match self.rule.folder {
            Some(id) => self.folder_ids.iter().position(|f| *f == id).map(|i| i + 1),
            // Its folder is gone: none is chosen until the user does.
            None => (!self.rule.moves).then_some(0),
        }
    }
}

/// What a rule looks for, and what it does, in words.
fn describe(rule: &Rule, folder: Option<&str>) -> (String, String) {
    let text = rule.text.as_str();
    let when = match rule.field {
        RuleField::From => fl!("rule-when-from", text = text),
        RuleField::To => fl!("rule-when-to", text = text),
        RuleField::Subject => fl!("rule-when-subject", text = text),
    };
    let mut then = Vec::new();
    if rule.moves {
        then.push(match folder {
            Some(folder) => fl!("rule-moves", folder = folder),
            None => fl!("rule-folder-gone"),
        });
    }
    if rule.mark_read {
        then.push(fl!("rule-mark-read"));
    }
    if rule.star {
        then.push(fl!("rule-star"));
    }
    (when, then.join(" · "))
}

impl App {
    fn edit_rule(&mut self, rule: Rule) {
        self.rule_run = None;
        self.rule_editor = Some(RuleEditor {
            rule,
            accounts: self
                .accounts
                .iter()
                .map(|a| a.config.email.clone())
                .collect(),
            fields: RuleField::ALL
                .into_iter()
                .map(|f| match f {
                    RuleField::From => fl!("from"),
                    RuleField::To => fl!("rule-to"),
                    RuleField::Subject => fl!("subject"),
                })
                .collect(),
            folders: Vec::new(),
            folder_ids: Vec::new(),
            new_folder: None,
            saving: false,
        });
        self.list_rule_folders();
    }

    /// The folders of the rule's account, to move to.
    fn list_rule_folders(&mut self) {
        let Some(editor) = &mut self.rule_editor else {
            return;
        };
        let folders: Vec<&Folder> = self
            .folders
            .get(&editor.rule.account_id)
            .into_iter()
            .flatten()
            // New mail does not belong among the sent messages or the drafts.
            .filter(|f| {
                !matches!(
                    f.role,
                    Some(FolderRole::Inbox | FolderRole::Sent | FolderRole::Drafts)
                ) || editor.rule.folder == Some(f.id)
            })
            .collect();
        editor.folders = std::iter::once(fl!("rule-stay"))
            .chain(folders.iter().map(|f| sidebar::folder_label(f)))
            .chain(std::iter::once(fl!("rule-new-folder")))
            .collect();
        editor.folder_ids = folders.iter().map(|f| f.id).collect();
    }

    pub(super) fn on_rule(&mut self, msg: RuleMsg) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let saved = |result: mail_core::error::Result<()>| {
            Message::Rule(RuleMsg::Saved(result.map_err(|e| e.to_string())))
        };
        match msg {
            RuleMsg::New => {
                if let Some(account) = self.accounts.first() {
                    self.edit_rule(Rule {
                        account_id: account.id,
                        ..Default::default()
                    });
                }
            }
            RuleMsg::FromMessage(id) => {
                let Ok(message) = service.message(id) else {
                    return Task::none();
                };
                self.edit_rule(Rule {
                    account_id: message.account_id,
                    text: message.from.email,
                    ..Default::default()
                });
                self.settings_tab = SettingsTab::Rules;
                self.settings_open = true;
            }
            RuleMsg::Edit(id) => {
                if let Some(rule) = self.rules.iter().find(|r| r.id == id) {
                    self.edit_rule(rule.clone());
                }
            }
            RuleMsg::Delete(id) => {
                self.rule_run = None;
                self.rules.retain(|r| r.id != id);
                return cosmic::task::future(async move { saved(service.delete_rule(id).await) });
            }
            RuleMsg::Account(i) => {
                if let (Some(editor), Some(account)) = (&mut self.rule_editor, self.accounts.get(i))
                    && !editor.saving
                    && editor.rule.account_id != account.id
                {
                    editor.rule.account_id = account.id;
                    // The folder was the other account's.
                    editor.rule.moves = false;
                    editor.rule.folder = None;
                    editor.new_folder = None;
                    self.list_rule_folders();
                }
            }
            RuleMsg::Save => {
                if let Some(editor) = self.rule_editor.as_mut().filter(|e| e.ready())
                    && let Some(name) = editor.new_folder.clone()
                {
                    // The form stays until the server has made the folder.
                    editor.saving = true;
                    let mut rule = editor.rule.clone();
                    return cosmic::task::future(async move {
                        let result = async {
                            rule.folder =
                                Some(service.create_folder(rule.account_id, &name).await?);
                            service.save_rule(&rule).await
                        }
                        .await;
                        Message::Rule(RuleMsg::SavedWithFolder(
                            result.map_err(|e: mail_core::error::Error| e.to_string()),
                        ))
                    });
                }
                if let Some(editor) = self.rule_editor.take_if(|e| e.ready()) {
                    let rule = editor.rule;
                    return cosmic::task::future(
                        async move { saved(service.save_rule(&rule).await) },
                    );
                }
            }
            RuleMsg::Cancel => {
                self.rule_editor = None;
                self.rule_run = None;
            }
            RuleMsg::SavedWithFolder(result) => {
                if result.is_ok() {
                    self.rule_editor.take_if(|e| e.saving);
                } else if let Some(editor) = &mut self.rule_editor {
                    editor.saving = false;
                }
                return self.on_rule(RuleMsg::Saved(result));
            }
            RuleMsg::Saved(result) => {
                self.rules = service.rules().unwrap_or_default();
                if let Err(e) = result {
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("rule-failed", error = e)))
                        .map(cosmic::Action::App);
                }
            }
            RuleMsg::AskRun(id) => match service.rule_matches(id) {
                Ok(messages) => self.rule_run = Some((id, messages)),
                Err(e) => {
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(e.to_string()))
                        .map(cosmic::Action::App);
                }
            },
            RuleMsg::Run => {
                if let Some((id, messages)) = self.rule_run.take() {
                    return cosmic::task::future(async move {
                        let result = service.run_rule(id, &messages).await;
                        Message::Done(result.map_err(|e| e.to_string()))
                    });
                }
            }
            edit => {
                let Some(editor) = self.rule_editor.as_mut().filter(|e| !e.saving) else {
                    return Task::none();
                };
                let rule = &mut editor.rule;
                match edit {
                    RuleMsg::Field(i) => {
                        rule.field = RuleField::ALL.get(i).copied().unwrap_or_default();
                    }
                    RuleMsg::Text(text) => rule.text = text,
                    RuleMsg::Folder(i) => editor.pick_folder(i),
                    RuleMsg::NewFolder(name) => editor.new_folder = Some(name),
                    RuleMsg::MarkRead(on) => rule.mark_read = on,
                    RuleMsg::Star(on) => rule.star = on,
                    _ => {}
                }
            }
        }
        Task::none()
    }

    /// The Rules page of Settings.
    pub(super) fn rule_settings(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let editing = self.rule_editor.as_ref();
        let mut list = widget::settings::section().title(fl!("rules"));
        if self.rules.is_empty() {
            list = list.add(widget::settings::item_row(vec![
                widget::text::caption(fl!("rules-none")).into(),
            ]));
        }
        for rule in &self.rules {
            list = list.add(self.rule_row(rule));
        }
        let page = widget::column::with_capacity(4)
            .spacing(spacing.space_m)
            .push(list);
        let page = match editing {
            Some(editor) => page.push(self.rule_form(editor)),
            None => page.push(widget::button::standard(fl!("rule-new")).on_press_maybe(
                (!self.accounts.is_empty()).then_some(Message::Rule(RuleMsg::New)),
            )),
        };
        page.push(widget::text::caption(fl!("rules-hint"))).into()
    }

    fn rule_row(&self, rule: &Rule) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let folder = rule.folder.and_then(|id| {
            let folder = self.folders.get(&rule.account_id)?.iter();
            folder
                .clone()
                .find(|f| f.id == id)
                .map(sidebar::folder_label)
        });
        let (when, mut then) = describe(rule, folder.as_deref());
        if self.accounts.len() > 1
            && let Some(account) = self.accounts.iter().find(|a| a.id == rule.account_id)
        {
            then = format!("{then} · {}", account.config.email);
        }
        let id = rule.id;
        let words = widget::column::with_capacity(2)
            .push(widget::text::body(when))
            .push(widget::text::caption(then))
            .width(Length::Fill);
        let row = widget::row::with_capacity(4)
            .spacing(spacing.space_xxs)
            .align_y(Alignment::Center)
            .push(words)
            .push(
                widget::button::text(fl!("rule-run"))
                    .on_press_maybe(rule.works().then_some(Message::Rule(RuleMsg::AskRun(id)))),
            )
            .push(
                widget::button::icon(icon::from_name("edit-symbolic"))
                    .tooltip(fl!("edit"))
                    .on_press(Message::Rule(RuleMsg::Edit(id))),
            )
            .push(
                widget::button::icon(icon::from_name("edit-delete-symbolic"))
                    .tooltip(fl!("delete"))
                    .on_press(Message::Rule(RuleMsg::Delete(id))),
            );
        // What it would change, before it does.
        let ask = self
            .rule_run
            .as_ref()
            .filter(|(run, _)| *run == id)
            .map(|(_, messages)| {
                widget::row::with_capacity(3)
                    .spacing(spacing.space_xs)
                    .align_y(Alignment::Center)
                    .push(
                        widget::text::body(fl!("rule-run-count", count = messages.len()))
                            .width(Length::Fill),
                    )
                    .push(
                        widget::button::standard(fl!("cancel"))
                            .on_press(Message::Rule(RuleMsg::Cancel)),
                    )
                    .push(
                        widget::button::suggested(fl!("rule-run-now")).on_press_maybe(
                            (!messages.is_empty()).then_some(Message::Rule(RuleMsg::Run)),
                        ),
                    )
            });
        widget::column::with_capacity(2)
            .spacing(spacing.space_xs)
            .push(row)
            .push_maybe(ask)
            .into()
    }

    fn rule_form<'a>(&'a self, editor: &'a RuleEditor) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let rule = &editor.rule;
        let account = self.accounts.iter().position(|a| a.id == rule.account_id);
        let field = RuleField::ALL.iter().position(|f| *f == rule.field);
        let folder = editor.picked_folder();
        let mut form = widget::settings::section().title(if rule.id == 0 {
            fl!("rule-new")
        } else {
            fl!("rule-edit")
        });
        if editor.accounts.len() > 1 {
            form = form.add(widget::settings::item(
                fl!("rule-account"),
                widget::dropdown(&editor.accounts, account, |i| {
                    Message::Rule(RuleMsg::Account(i))
                }),
            ));
        }
        let mut form = form
            .add(widget::settings::item_row(vec![
                widget::dropdown(&editor.fields, field, |i| Message::Rule(RuleMsg::Field(i)))
                    .into(),
                widget::text::body(fl!("rule-contains")).into(),
                widget::text_input(fl!("rule-text"), rule.text.as_str())
                    .on_input(|text| Message::Rule(RuleMsg::Text(text)))
                    .on_submit(|_| Message::Rule(RuleMsg::Save))
                    .width(Length::Fill)
                    .into(),
            ]))
            .add(widget::settings::item(
                fl!("rule-folder"),
                widget::dropdown(&editor.folders, folder, |i| {
                    Message::Rule(RuleMsg::Folder(i))
                }),
            ));
        if let Some(name) = &editor.new_folder {
            form = form.add(widget::settings::item_row(vec![
                widget::text_input(fl!("rule-new-folder-name"), name.as_str())
                    .on_input(|name| Message::Rule(RuleMsg::NewFolder(name)))
                    .on_submit(|_| Message::Rule(RuleMsg::Save))
                    .width(Length::Fill)
                    .into(),
            ]));
        }
        let form = form
            .add(widget::settings::item(
                fl!("rule-mark-read"),
                widget::toggler(rule.mark_read)
                    .on_toggle(|on| Message::Rule(RuleMsg::MarkRead(on))),
            ))
            .add(widget::settings::item(
                fl!("rule-star"),
                widget::toggler(rule.star).on_toggle(|on| Message::Rule(RuleMsg::Star(on))),
            ));
        let buttons = widget::row::with_capacity(3)
            .spacing(spacing.space_xs)
            .push(widget::space::horizontal())
            .push(
                widget::button::standard(fl!("cancel"))
                    .on_press_maybe((!editor.saving).then_some(Message::Rule(RuleMsg::Cancel))),
            )
            .push(
                widget::button::suggested(fl!("save"))
                    .on_press_maybe(editor.ready().then_some(Message::Rule(RuleMsg::Save))),
            );
        widget::column::with_capacity(2)
            .spacing(spacing.space_s)
            .push(form)
            .push(buttons)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_can_go_to_a_folder_that_is_made_with_it() {
        let mut editor = RuleEditor {
            rule: Rule {
                text: "shop".into(),
                ..Default::default()
            },
            accounts: Vec::new(),
            fields: Vec::new(),
            folders: Vec::new(),
            folder_ids: vec![7, 8],
            new_folder: None,
            saving: false,
        };
        assert_eq!(editor.picked_folder(), Some(0));
        assert!(!editor.ready(), "it does nothing yet");
        editor.pick_folder(2);
        assert_eq!(
            (editor.rule.folder, editor.picked_folder()),
            (Some(8), Some(2))
        );
        assert!(editor.ready());
        // The entry after the folders: a name is needed first.
        editor.pick_folder(3);
        assert_eq!(
            (editor.rule.folder, editor.picked_folder()),
            (None, Some(3))
        );
        assert!(!editor.ready());
        editor.new_folder = Some("Receipts".into());
        assert!(editor.ready());
        editor.saving = true;
        assert!(!editor.ready(), "not twice");
        // Back to staying in the inbox: no folder is made.
        editor.pick_folder(0);
        assert_eq!(
            (editor.new_folder.as_deref(), editor.rule.moves),
            (None, false)
        );
    }
}
