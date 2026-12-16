// SPDX-License-Identifier: GPL-3.0-only

//! Spell checking with the dictionaries installed on the desktop
//! (Hunspell's, which most programs share), and the words the user added,
//! kept where other programs find them too (Enchant's personal
//! dictionary). Words never leave this computer and are never logged.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use unicode_segmentation::UnicodeSegmentation;

/// In the settings: the desktop's language, or no checking. Anything else
/// is a dictionary's language.
pub const DESKTOP: &str = "system";
pub const OFF: &str = "off";

/// A dictionary that can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// As its files are named: "en_US", "de".
    pub language: String,
    /// The word list; the rules are beside it, ending in `.aff`.
    dic: PathBuf,
}

/// The dictionaries on this computer, by language.
pub fn installed() -> Vec<Installed> {
    let data = std::env::var_os("XDG_DATA_DIRS")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut folders: Vec<PathBuf> = dirs::data_dir().into_iter().collect();
    folders.extend(std::env::split_paths(&data));
    // Where they always are, whatever the session says.
    folders.push("/usr/share".into());
    let folders: Vec<PathBuf> = folders
        .iter()
        .flat_map(|d| {
            [
                d.join("hunspell"),
                d.join("myspell/dicts"),
                d.join("myspell"),
            ]
        })
        .collect();
    installed_in(&folders)
}

fn installed_in(folders: &[PathBuf]) -> Vec<Installed> {
    // One dictionary often has many names (ar_AE, ar_BH… are all "ar"):
    // the shortest stands for it.
    let mut found: HashMap<PathBuf, Installed> = HashMap::new();
    let mut languages = HashSet::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut here = Vec::new();
        for dic in entries.flatten().map(|e| e.path()) {
            let Some(language) = dic
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|_| dic.extension().is_some_and(|e| e == "dic"))
                .map(|s| s.replace('-', "_"))
                .filter(|s| is_language(s))
            else {
                continue;
            };
            if dic.with_extension("aff").is_file()
                && let Ok(real) = dic.canonicalize()
                // An earlier folder's goes first.
                && !languages.contains(&language)
            {
                here.push((real, Installed { language, dic }));
            }
        }
        here.sort_by_key(|(_, i)| (i.language.len(), i.language.clone()));
        for (real, dictionary) in here {
            languages.insert(dictionary.language.clone());
            found.entry(real).or_insert(dictionary);
        }
    }
    let mut found: Vec<Installed> = found.into_values().collect();
    found.sort_by(|a, b| a.language.cmp(&b.language));
    found
}

/// "en", "en_US", "sr_Latn_RS"; not "hyph_de" or "de_DE_frami".
fn is_language(name: &str) -> bool {
    let mut parts = name.split('_');
    parts
        .next()
        .is_some_and(|l| (2..=3).contains(&l.len()) && l.chars().all(|c| c.is_ascii_lowercase()))
        && parts.all(|p| {
            (2..=4).contains(&p.len())
                && p.starts_with(|c: char| c.is_ascii_uppercase() || c.is_ascii_digit())
                && p.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

/// The desktop's languages, the first choice first: "en_US".
fn desktop_languages() -> Vec<String> {
    i18n_embed::DesktopLanguageRequester::requested_languages()
        .iter()
        .map(|l| l.to_string().replace('-', "_"))
        .collect()
}

/// The dictionary for the first of these languages that has one: the very
/// one, else one of the same language.
fn best<'a>(languages: &[String], installed: &'a [Installed]) -> Option<&'a Installed> {
    languages.iter().find_map(|wanted| {
        let base = wanted.split('_').next().unwrap_or(wanted);
        let home = match base {
            "en" => "en_US".to_owned(),
            _ => format!("{base}_{}", base.to_uppercase()),
        };
        [wanted.as_str(), base, &home]
            .iter()
            .find_map(|name| installed.iter().find(|i| i.language == *name))
            .or_else(|| {
                installed
                    .iter()
                    .find(|i| i.language.split('_').next() == Some(base))
            })
    })
}

/// The language checked with the desktop's one, if it has a dictionary.
pub fn desktop_language(installed: &[Installed]) -> Option<&str> {
    best(&desktop_languages(), installed).map(|i| i.language.as_str())
}

/// A language's own name, with the country where there are several:
/// "English (US)". Its code when the name is not known.
pub fn language_name(code: &str) -> String {
    const NAMES: &[(&str, &str)] = &[
        ("af", "Afrikaans"),
        ("an", "Aragonés"),
        ("ar", "العربية"),
        ("be", "Беларуская"),
        ("bg", "Български"),
        ("bn", "বাংলা"),
        ("br", "Brezhoneg"),
        ("bs", "Bosanski"),
        ("ca", "Català"),
        ("cs", "Čeština"),
        ("cy", "Cymraeg"),
        ("da", "Dansk"),
        ("de", "Deutsch"),
        ("el", "Ελληνικά"),
        ("en", "English"),
        ("eo", "Esperanto"),
        ("es", "Español"),
        ("et", "Eesti"),
        ("eu", "Euskara"),
        ("fa", "فارسی"),
        ("fi", "Suomi"),
        ("fr", "Français"),
        ("ga", "Gaeilge"),
        ("gd", "Gàidhlig"),
        ("gl", "Galego"),
        ("gu", "ગુજરાતી"),
        ("he", "עברית"),
        ("hi", "हिन्दी"),
        ("hr", "Hrvatski"),
        ("hu", "Magyar"),
        ("id", "Bahasa Indonesia"),
        ("is", "Íslenska"),
        ("it", "Italiano"),
        ("kk", "Қазақша"),
        ("ko", "한국어"),
        ("lt", "Lietuvių"),
        ("lv", "Latviešu"),
        ("ml", "മലയാളം"),
        ("nb", "Norsk bokmål"),
        ("ne", "नेपाली"),
        ("nl", "Nederlands"),
        ("nn", "Norsk nynorsk"),
        ("oc", "Occitan"),
        ("pl", "Polski"),
        ("pt", "Português"),
        ("ro", "Română"),
        ("ru", "Русский"),
        ("sk", "Slovenčina"),
        ("sl", "Slovenščina"),
        ("sq", "Shqip"),
        ("sr", "Српски"),
        ("sv", "Svenska"),
        ("sw", "Kiswahili"),
        ("ta", "தமிழ்"),
        ("te", "తెలుగు"),
        ("th", "ไทย"),
        ("tr", "Türkçe"),
        ("uk", "Українська"),
        ("uz", "Oʻzbekcha"),
        ("vi", "Tiếng Việt"),
    ];
    let (base, rest) = code.split_once('_').unwrap_or((code, ""));
    match NAMES.iter().find(|(c, _)| *c == base) {
        Some((_, name)) if rest.is_empty() => (*name).to_owned(),
        Some((_, name)) => format!("{name} ({})", rest.replace('_', ", ")),
        None => code.to_owned(),
    }
}

/// Checks words against one dictionary and the user's own words.
pub struct Checker {
    dictionary: spellbook::Dictionary,
    /// The letters its words are written with: one in another script is
    /// another language's, not misspelled.
    letters: HashSet<char>,
    /// Words added by the user, or ignored until the app is closed.
    own: RwLock<HashSet<String>>,
    /// The file the added ones are kept in.
    personal: Option<PathBuf>,
    /// Words checked before, and whether they are right.
    checked: Mutex<HashMap<String, bool>>,
}

impl std::fmt::Debug for Checker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Checker")
    }
}

impl Checker {
    /// Reads the dictionary chosen in the settings (takes a moment: not on
    /// the UI thread). `None` when checking is off or there is none.
    pub fn load(choice: &str) -> Option<Self> {
        if choice == OFF {
            return None;
        }
        let installed = installed();
        let dictionary = if choice == DESKTOP {
            best(&desktop_languages(), &installed)
        } else {
            installed.iter().find(|i| i.language == choice)
        };
        let Some(dictionary) = dictionary else {
            tracing::info!(choice, "no dictionary to check spelling with");
            return None;
        };
        // Enchant's file, shared with other programs.
        let personal = dirs::config_dir().map(|d| {
            d.join("enchant")
                .join(format!("{}.dic", dictionary.language))
        });
        match Self::read(&dictionary.dic, personal) {
            Ok(checker) => {
                tracing::info!(language = dictionary.language, "checking spelling");
                Some(checker)
            }
            Err(e) => {
                tracing::warn!(language = dictionary.language, "dictionary not usable: {e}");
                None
            }
        }
    }

    fn read(dic: &Path, personal: Option<PathBuf>) -> Result<Self, String> {
        let read = |path: &Path| std::fs::read(path).map_err(|e| e.to_string());
        let (aff, dic) = (read(&dic.with_extension("aff"))?, read(dic)?);
        let encoding = encoding(&aff)?;
        let (aff, dic) = (encoding.decode(&aff).0, encoding.decode(&dic).0);
        let own = personal
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|text| {
                text.lines()
                    .map(str::trim)
                    .filter(|w| !w.is_empty() && !w.starts_with('#'))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            dictionary: spellbook::Dictionary::new(&aff, &dic).map_err(|e| e.to_string())?,
            letters: dic
                .lines()
                .skip(1)
                .filter_map(|l| l.split(['/', '\t', ' ']).next())
                .flat_map(str::chars)
                .filter(|c| c.is_alphabetic())
                .flat_map(char::to_lowercase)
                .collect(),
            own: RwLock::new(own),
            personal,
            checked: Mutex::default(),
        })
    }

    /// Whether the word is spelled right (or not for this dictionary to
    /// say).
    fn is_right(&self, word: &str) -> bool {
        let word = word.replace('’', "'");
        let mut checked = self.checked.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(right) = checked.get(&word) {
            return *right;
        }
        let right = self.is_own(&word)
            || !word
                .chars()
                .flat_map(char::to_lowercase)
                .any(|c| self.letters.contains(&c))
            || self.dictionary.check(&word);
        checked.insert(word, right);
        right
    }

    fn is_own(&self, word: &str) -> bool {
        let own = self.own.read().unwrap_or_else(|e| e.into_inner());
        own.contains(word) || own.contains(&word.to_lowercase())
    }

    /// What may have been meant, the likeliest first. Can take half a
    /// second: not on the UI thread.
    pub fn suggest(&self, word: &str) -> Vec<String> {
        const MOST: usize = 5;
        let mut found = Vec::new();
        self.dictionary.suggest(&word.replace('’', "'"), &mut found);
        found.truncate(MOST);
        found
    }

    /// Takes the word as right until the app is closed.
    pub fn ignore(&self, word: &str) {
        self.own
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(word.replace('’', "'"));
        self.checked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Takes the word as right from now on, here and in other programs.
    pub fn add(&self, word: &str) -> std::io::Result<()> {
        self.ignore(word);
        let Some(path) = &self.personal else {
            return Ok(());
        };
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        // The last line may have been left without its end.
        let open_end = std::fs::read(path).is_ok_and(|t| t.last().is_some_and(|b| *b != b'\n'));
        let start = if open_end { "\n" } else { "" };
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(format!("{start}{}\n", word.replace('’', "'")).as_bytes())
    }

    /// The misspelled words of a message, line by line.
    pub fn misspelled<'a>(
        &self,
        lines: impl Iterator<Item = std::borrow::Cow<'a, str>>,
    ) -> Vec<Vec<Range<usize>>> {
        let mut text = Text::default();
        lines
            .map(|line| {
                let mut words = text.words(&line);
                words.retain(|w| !self.is_right(&line[w.clone()]));
                words
            })
            .collect()
    }
}

/// The encoding the rules file names; the word list has it too.
fn encoding(aff: &[u8]) -> Result<&'static encoding_rs::Encoding, String> {
    let name = aff
        .split(|b| *b == b'\n')
        .map(String::from_utf8_lossy)
        .find_map(|line| {
            let mut words = line.trim_start_matches('\u{feff}').split_whitespace();
            (words.next() == Some("SET")).then(|| words.next().unwrap_or_default().to_owned())
        })
        .unwrap_or_else(|| "ISO8859-1".into());
    // Hunspell's names for them, as the web knows them.
    let label = name
        .replace("ISO8859", "ISO-8859")
        .replace("microsoft-cp", "windows-")
        .replace("TIS620-2533", "TIS-620");
    encoding_rs::Encoding::for_label(label.as_bytes())
        .ok_or_else(|| format!("unknown encoding {name}"))
}

/// Finds the words to check in a message written in Markdown: not code,
/// links, addresses, quotes or the signature.
#[derive(Default)]
struct Text {
    in_code: bool,
    in_signature: bool,
}

impl Text {
    /// The next line's.
    fn words(&mut self, line: &str) -> Vec<Range<usize>> {
        let start = line.trim_start();
        if start.starts_with("```") {
            self.in_code = !self.in_code;
            return Vec::new();
        }
        self.in_signature |= line.trim_end() == "--" && !self.in_code;
        if self.in_code || self.in_signature || start.starts_with('>') {
            return Vec::new();
        }
        // What is not prose is blanked out, so that places stay the same.
        let mut prose = line.to_owned();
        blank_between(&mut prose, "`", "`");
        blank_between(&mut prose, "](", ")");
        blank_between(&mut prose, "<", ">");
        let mut at = 0;
        for token in prose.clone().split(char::is_whitespace) {
            if token.contains("://") || token.contains('@') || token.starts_with("www.") {
                blank(&mut prose, at..at + token.len());
            }
            at += token.len();
            at += prose[at..].chars().next().map_or(0, char::len_utf8);
        }
        prose
            .unicode_word_indices()
            .filter(|(_, word)| is_prose(word))
            .map(|(at, word)| at..at + word.len())
            .collect()
    }
}

/// Not a number, a file or site name, an abbreviation in capitals, or a
/// name written LikeThis.
fn is_prose(word: &str) -> bool {
    word.chars().nth(1).is_some()
        && !word.contains(['.', '_', ':'])
        && !word.chars().any(char::is_numeric)
        && !word.chars().skip(1).any(char::is_uppercase)
}

fn blank(text: &mut String, range: Range<usize>) {
    let spaces = " ".repeat(range.len());
    text.replace_range(range, &spaces);
}

/// Blanks out what is between these marks, and the marks.
fn blank_between(text: &mut String, open: &str, close: &str) {
    let mut from = 0;
    while let Some(start) = text[from..].find(open).map(|i| from + i) {
        let inside = start + open.len();
        let Some(end) = text[inside..].find(close).map(|i| inside + i + close.len()) else {
            return;
        };
        blank(text, start..end);
        from = end;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A checker that knows a few words.
    pub(crate) fn checker(personal: Option<PathBuf>) -> Checker {
        let dir = tempfile::tempdir().unwrap();
        let dic = dir.path().join("en_US.dic");
        std::fs::write(
            dic.with_extension("aff"),
            "SET UTF-8\nTRY esianrtolcdugmphbyfvkwz'\nSFX S Y 1\nSFX S 0 s .\n",
        )
        .unwrap();
        std::fs::write(&dic, "7\nthe\nquick\nfox/S\ndon't\nsee\nhello\nis\n").unwrap();
        Checker::read(&dic, personal).unwrap()
    }

    fn wrong(checker: &Checker, text: &str) -> Vec<String> {
        let lines: Vec<&str> = text.split('\n').collect();
        checker
            .misspelled(lines.iter().map(|l| (*l).into()))
            .into_iter()
            .zip(&lines)
            .flat_map(|(words, line)| words.into_iter().map(|w| line[w].to_owned()))
            .collect()
    }

    #[test]
    fn misspelled_words_are_found() {
        let checker = checker(None);
        assert_eq!(
            wrong(&checker, "Teh quick foxes, the foxs"),
            ["Teh", "foxes"]
        );
        assert!(wrong(&checker, "Hello! The FOX. **don't** don’t").is_empty());
        assert_eq!(
            wrong(&checker, "hello **wrld**\nthe hwllo"),
            ["wrld", "hwllo"]
        );
        assert_eq!(
            checker.suggest("teh").first().map(String::as_str),
            Some("the")
        );
    }

    #[test]
    fn only_prose_is_checked() {
        let checker = checker(None);
        for text in [
            "see https://exmaple.org/pth the www.exmaple.org",
            "see [the fox](https://exmaple.org/pth)",
            "see bob.smiht@exmaple.org, <jnae@x.org>",
            "see `lts -x` the",
            "```\nfn mian\n```",
            "> quotd txt",
            "hello\n\n-- \nAdda Lovlace",
            "see v2beta NASA GitHub notes.txt x",
            // Another script is another language.
            "hello привет नमस्ते",
        ] {
            assert!(wrong(&checker, text).is_empty(), "{text}");
        }
        assert_eq!(wrong(&checker, "`code` wrld"), ["wrld"]);
        assert_eq!(wrong(&checker, "```\nxx\n```\nwrld"), ["wrld"]);
        assert_eq!(wrong(&checker, "é  `ü` wrld a < b"), ["wrld"]);
    }

    #[test]
    fn added_words_are_kept_and_ignored_ones_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("enchant/en_US.dic");
        let first = checker(Some(file.clone()));
        assert_eq!(wrong(&first, "Postnova wrld"), ["Postnova", "wrld"]);
        first.add("Postnova").unwrap();
        first.ignore("wrld");
        assert!(wrong(&first, "Postnova wrld").is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "Postnova\n");
        // Another program left its last line open.
        std::fs::write(&file, "Postnova\nfoo").unwrap();
        let second = checker(Some(file.clone()));
        assert_eq!(wrong(&second, "Postnova foo Foo wrld"), ["wrld"]);
        second.add("bar").unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "Postnova\nfoo\nbar\n"
        );
    }

    #[test]
    fn dictionaries_are_found_once_under_their_shortest_name() {
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str| std::fs::write(dir.path().join(name), "").unwrap();
        for name in ["ar", "de_DE_frami", "en_US", "fr-FR", "hyph_de"] {
            put(&format!("{name}.dic"));
            put(&format!("{name}.aff"));
        }
        put("it.dic"); // no rules
        for (link, to) in [("ar_AE", "ar"), ("de_DE", "de_DE_frami")] {
            for end in ["dic", "aff"] {
                std::os::unix::fs::symlink(
                    format!("{to}.{end}"),
                    dir.path().join(format!("{link}.{end}")),
                )
                .unwrap();
            }
        }
        let found = installed_in(&[dir.path().to_owned(), "/nowhere".into()]);
        let languages: Vec<&str> = found.iter().map(|i| i.language.as_str()).collect();
        assert_eq!(languages, ["ar", "de_DE", "en_US", "fr_FR"]);
    }

    #[test]
    fn the_desktop_language_gets_the_nearest_dictionary() {
        let installed: Vec<Installed> = ["ar", "de_AT", "de_DE", "en_GB", "en_US"]
            .map(|l| Installed {
                language: l.into(),
                dic: PathBuf::new(),
            })
            .to_vec();
        let pick = |languages: &[&str]| {
            let languages: Vec<String> = languages.iter().map(|l| (*l).into()).collect();
            best(&languages, &installed).map(|i| i.language.clone())
        };
        assert_eq!(pick(&["en_GB"]).as_deref(), Some("en_GB"));
        assert_eq!(pick(&["en_IN"]).as_deref(), Some("en_US"));
        assert_eq!(pick(&["de_LU", "en_US"]).as_deref(), Some("de_DE"));
        assert_eq!(pick(&["ar_EG"]).as_deref(), Some("ar"));
        assert_eq!(pick(&["ja_JP", "en_GB"]).as_deref(), Some("en_GB"));
        assert_eq!(pick(&["ja_JP"]), None);
    }

    #[test]
    fn old_encodings_are_read() {
        assert_eq!(
            encoding(b"SET ISO8859-1\r\n").unwrap().name(),
            "windows-1252"
        );
        assert_eq!(
            encoding(b"FLAG long\nSET\tUTF-8\n").unwrap().name(),
            "UTF-8"
        );
        assert_eq!(
            encoding(b"SET microsoft-cp1251").unwrap().name(),
            "windows-1251"
        );
        assert!(encoding(b"SET ISCII-DEVANAGARI").is_err());
    }

    /// Every dictionary on this computer can be used:
    /// `cargo test installed_dictionaries -- --ignored --nocapture`.
    #[test]
    #[ignore = "depends on what is installed"]
    fn installed_dictionaries_load() {
        for i in installed() {
            let started = std::time::Instant::now();
            let result = Checker::read(&i.dic, None).map(|c| c.letters.len());
            println!("{} {:?} {result:?}", i.language, started.elapsed());
        }
    }
}
