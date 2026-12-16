// SPDX-License-Identifier: GPL-3.0-only

//! The composer's spell checking: reading the dictionary when a message
//! is first written, and corrections.

use std::sync::Arc;

use super::*;
use crate::spelling::{self, Checker};

/// The dictionary in use.
#[derive(Debug, Default)]
pub struct Spelling {
    /// The setting it was read for, and what came of it.
    loaded: Option<(String, Option<Arc<Checker>>)>,
    /// The setting one is being read for.
    loading: Option<String>,
    /// The languages that can be picked in the settings, and their names.
    choices: Vec<String>,
    pub labels: Vec<String>,
}

impl Spelling {
    /// Looks for dictionaries, when the settings open.
    pub fn find_languages(&mut self) {
        let installed = spelling::installed();
        let desktop = match spelling::desktop_language(&installed) {
            Some(language) => fl!(
                "spelling-desktop",
                language = spelling::language_name(language)
            ),
            None => fl!("spelling-none"),
        };
        let mut languages: Vec<(String, String)> = installed
            .into_iter()
            .map(|i| (spelling::language_name(&i.language), i.language))
            .collect();
        languages.sort_by_key(|(name, _)| name.to_lowercase());
        (self.labels, self.choices) = [
            (desktop, spelling::DESKTOP.to_owned()),
            (fl!("spelling-off"), spelling::OFF.to_owned()),
        ]
        .into_iter()
        .chain(languages)
        .unzip();
    }

    pub fn position(&self, choice: &str) -> Option<usize> {
        self.choices.iter().position(|c| c == choice)
    }
}

impl App {
    pub(super) fn on_set_spelling(&mut self, index: usize) {
        if let Some(choice) = self.spelling.choices.get(index) {
            self.settings.spelling = choice.clone();
            self.settings.save();
        }
    }

    /// Gives an open composer its dictionary, reading it first when it is
    /// not the one at hand.
    pub(super) fn sync_spelling(&mut self) -> Task<Message> {
        let Some(composer) = &mut self.composer else {
            return Task::none();
        };
        let wanted = &self.settings.spelling;
        if let Some((choice, checker)) = &self.spelling.loaded
            && choice == wanted
        {
            composer.set_checker(checker.as_ref());
            return Task::none();
        }
        if self.spelling.loading.as_ref() == Some(wanted) {
            return Task::none();
        }
        self.spelling.loading = Some(wanted.clone());
        let choice = wanted.clone();
        cosmic::task::future(async move {
            let checker = tokio::task::spawn_blocking({
                let choice = choice.clone();
                move || Checker::load(&choice).map(Arc::new)
            })
            .await
            .unwrap_or_default();
            Message::SpellingLoaded(choice, checker)
        })
    }

    pub(super) fn on_spelling_loaded(&mut self, choice: String, checker: Option<Arc<Checker>>) {
        // Another may have been picked meanwhile.
        if self.spelling.loading.as_ref() == Some(&choice) {
            self.spelling.loading = None;
            self.spelling.loaded = Some((choice, checker));
        }
    }
}

/// Looks up what a misspelled word may have been.
pub(super) fn suggest(checker: Arc<Checker>, word: String) -> Task<Message> {
    cosmic::task::future(async move {
        let found = tokio::task::spawn_blocking({
            let word = word.clone();
            move || checker.suggest(&word)
        })
        .await
        .unwrap_or_default();
        Message::Composer(composer::Msg::Corrections(word, found))
    })
}
