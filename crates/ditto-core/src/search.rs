use regex::{Regex, RegexBuilder};
use rusqlite::types::ValueRef;
use rusqlite::{Error, OptionalExtension, Result, Row, params};
use serde::{Deserialize, Serialize};

use crate::ordering::order_column;
use crate::{Clip, History, ROOT_GROUP_ID, sticky_column};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub enum SearchMode {
    #[default]
    Contains,
    Wildcard,
    Regex,
}

impl SearchMode {
    /// The mode the Toggle Search Method action moves to, in original Ditto's
    /// order: wildcard, then contains, then regex, then back to wildcard.
    pub const fn toggled(self) -> Self {
        match self {
            Self::Wildcard => Self::Contains,
            Self::Contains => Self::Regex,
            Self::Regex => Self::Wildcard,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct SearchOptions {
    pub description: bool,
    pub full_text: bool,
    pub quick_paste: bool,
    pub mode: SearchMode,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            description: true,
            full_text: false,
            quick_paste: false,
            mode: SearchMode::Contains,
        }
    }
}

impl SearchOptions {
    pub fn targets(mut self, query: &str) -> (Self, &str) {
        let prefix = query.get(..3);
        if matches!(prefix, Some("/q " | "\\q " | "/f " | "\\f ")) {
            self.description = false;
            self.quick_paste = matches!(prefix, Some("/q " | "\\q "));
            self.full_text = !self.quick_paste;
            return (self, query[3..].trim());
        }
        self.description |= !self.full_text && !self.quick_paste;
        (self, query.trim())
    }
}

enum Matcher {
    Contains(String),
    Wildcard(WildcardTerms),
    Regex(Regex),
}

fn regex(pattern: &str) -> Result<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .map_err(|error| Error::ToSqlConversionFailure(Box::new(error)))
}

impl Matcher {
    fn new(mode: SearchMode, query: &str) -> Result<Self> {
        Ok(match mode {
            SearchMode::Contains => Self::Contains(query.to_lowercase()),
            SearchMode::Wildcard => Self::Wildcard(wildcard_terms(query)?),
            SearchMode::Regex => Self::Regex(regex(query)?),
        })
    }

    fn matches(&self, text: &str) -> bool {
        match self {
            Self::Contains(query) => text.to_lowercase().contains(query),
            Self::Wildcard(alternatives) => alternatives.iter().any(|terms| {
                terms
                    .iter()
                    .all(|(not, regex)| regex.is_match(text) != *not)
            }),
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}

type WildcardTerms = Vec<Vec<(bool, Regex)>>;

fn wildcard_terms(query: &str) -> Result<WildcardTerms> {
    let query = query.replace(['[', ']'], " ");
    let mut terms = vec![Vec::new()];
    let mut word = String::new();
    let mut quoted = false;
    let mut phrase = false;
    let mut not = false;
    let mut or = false;
    for ch in query.chars().map(Some).chain(std::iter::once(None)) {
        if ch == Some('"') {
            quoted = !quoted;
            phrase = true;
        } else if ch.is_none() || (ch == Some(' ') && !quoted) {
            if word.is_empty() {
                continue;
            }
            match (phrase || ch.is_none(), word.to_ascii_uppercase().as_str()) {
                (false, "NOT" | "!") => not = true,
                (false, "OR") => or = true,
                (false, "AND") => or = false,
                _ => {
                    if or && !terms.last().unwrap().is_empty() {
                        terms.push(Vec::new());
                    }
                    terms
                        .last_mut()
                        .unwrap()
                        .push((not, wildcard_pattern(&word)?));
                    or = false;
                    not = false;
                }
            }
            word.clear();
            phrase = false;
        } else if let Some(ch) = ch {
            word.push(ch);
        }
    }
    Ok(terms)
}

fn wildcard_pattern(word: &str) -> Result<Regex> {
    let mut pattern = String::from("(?s)");
    let mut literal = String::new();
    for ch in word.chars() {
        match ch {
            '*' | '%' | '_' => {
                pattern.push_str(&regex::escape(&literal));
                literal.clear();
                pattern.push_str(if ch == '_' { "." } else { ".*" });
            }
            _ => literal.push(ch),
        }
    }
    pattern.push_str(&regex::escape(&literal));
    regex(&pattern)
}

impl History {
    pub fn quick_paste_search(
        &self,
        group_id: i64,
        query: &str,
        options: SearchOptions,
        starred_only: bool,
        limit: u32,
    ) -> Result<Vec<Clip>> {
        self.quick_paste_search_page(group_id, query, options, starred_only, 0, limit)
    }

    /// Like [`History::quick_paste_search`], but skips the first `offset`
    /// matches, so a long list can be read one page at a time.
    pub fn quick_paste_search_page(
        &self,
        group_id: i64,
        query: &str,
        options: SearchOptions,
        starred_only: bool,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Clip>> {
        self.search_rows(
            group_id,
            query,
            offset,
            limit,
            Some((options, starred_only)),
        )
    }

    pub(super) fn search_rows(
        &self,
        group_id: i64,
        query: &str,
        offset: u32,
        limit: u32,
        options: Option<(SearchOptions, bool)>,
    ) -> Result<Vec<Clip>> {
        let (selected, starred_only) = options.unwrap_or_default();
        let (targets, text) = if options.is_some() {
            selected.targets(query)
        } else {
            (selected, query)
        };
        let has_query = !query.is_empty() && !text.is_empty();
        let advanced = options.is_some() && has_query;
        let matcher = advanced
            .then(|| Matcher::new(targets.mode, text))
            .transpose()?;
        let order_scope = if starred_only {
            ROOT_GROUP_ID
        } else {
            group_id
        };
        let sticky = sticky_column(order_scope)?;
        let order = order_column(order_scope);
        let parent =
            (!starred_only && (group_id != ROOT_GROUP_ID || !has_query)).then_some(group_id);
        let scope = if parent.is_some() {
            "Main.lParentID = ?1"
        } else {
            "?1 IS NULL"
        };
        let starred = if starred_only {
            "AND Main.bIsGroup = 0 AND Main.starred = 1"
        } else {
            ""
        };
        let (full_text, join) = if advanced && targets.full_text {
            (
                "Data.ooData",
                "LEFT JOIN Data ON Data.lParentID = Main.lID AND Data.strClipBoardFormat = 'CF_UNICODETEXT'",
            )
        } else {
            ("NULL", "")
        };
        let mut statement = self.0.prepare_cached(&format!(
            "SELECT Main.lID, Main.mText, Main.thumbnail, Main.bIsGroup, Main.lParentID,
                    Main.{sticky} IS NOT NULL, Main.quickPasteText, {full_text},
                    Main.retentionProtected
             FROM Main {join} WHERE {scope} {starred} AND (?2 IS NULL OR instr(Main.searchText, ?2) > 0)
             ORDER BY Main.{sticky} DESC NULLS LAST, Main.bIsGroup ASC, Main.{order} DESC, Main.lID DESC
             LIMIT ?3 OFFSET ?4"
        ))?;
        let legacy = options.is_none().then(|| query.to_lowercase());
        let (sql_limit, sql_offset) = if advanced {
            (-1, 0)
        } else {
            (i64::from(limit), i64::from(offset))
        };
        let mut rows = statement.query(params![parent, legacy, sql_limit, sql_offset])?;
        let mut clips = Vec::new();
        let mut skip = if advanced { offset } else { 0 };
        while clips.len() < limit as usize {
            let Some(row) = rows.next()? else { break };
            if let Some(matcher) = &matcher
                && !(targets.description && matches_column(row, 1, matcher)?
                    || targets.quick_paste && matches_column(row, 6, matcher)?
                    || targets.full_text && matches_column(row, 7, matcher)?)
            {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            clips.push(Clip {
                id: row.get(0)?,
                preview: row.get(1)?,
                thumbnail: row.get(2)?,
                is_group: row.get(3)?,
                parent_id: row.get(4)?,
                is_sticky: row.get(5)?,
                retention_protected: row.get(8)?,
            });
        }
        Ok(clips)
    }

    pub fn clip_search_metadata(&self, id: i64) -> Result<Option<(bool, Option<String>)>> {
        self.0
            .query_row(
                "SELECT starred, quickPasteText FROM Main WHERE lID = ?1 AND bIsGroup = 0",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
    }

    pub fn toggle_starred(&self, id: i64) -> Result<()> {
        self.0.execute(
            "UPDATE Main SET starred = NOT starred WHERE lID = ?1 AND bIsGroup = 0",
            [id],
        )?;
        Ok(())
    }

    pub fn set_quick_paste_text(&self, id: i64, text: &str) -> Result<()> {
        self.0.execute(
            "UPDATE Main SET quickPasteText = NULLIF(?2, '') WHERE lID = ?1 AND bIsGroup = 0",
            params![id, text.trim()],
        )?;
        Ok(())
    }
}

fn matches_column(row: &Row<'_>, index: usize, matcher: &Matcher) -> Result<bool> {
    Ok(match row.get_ref(index)? {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            matcher.matches(&String::from_utf8_lossy(bytes))
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn toggling_the_search_method_cycles_like_original_ditto() {
        assert_eq!(SearchMode::Wildcard.toggled(), SearchMode::Contains);
        assert_eq!(SearchMode::Contains.toggled(), SearchMode::Regex);
        assert_eq!(SearchMode::Regex.toggled(), SearchMode::Wildcard);
    }

    #[test]
    fn pages_join_up_to_the_whole_list() -> Result<()> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        for index in 0..25 {
            let parity = if index % 2 == 0 { "even" } else { "odd" };
            history.capture(&format!("clip {index} {parity}"))?;
        }
        let options = SearchOptions::default();
        for query in ["", "even"] {
            let whole =
                history.quick_paste_search(ROOT_GROUP_ID, query, options, false, u32::MAX)?;
            let mut paged = Vec::new();
            loop {
                let page = history.quick_paste_search_page(
                    ROOT_GROUP_ID,
                    query,
                    options,
                    false,
                    paged.len() as u32,
                    4,
                )?;
                let done = page.len() < 4;
                paged.extend(page.into_iter().map(|clip| clip.id));
                if done {
                    break;
                }
            }
            assert_eq!(paged, whole.iter().map(|clip| clip.id).collect::<Vec<_>>());
            assert_eq!(whole.len(), if query.is_empty() { 25 } else { 13 });
        }
        Ok(())
    }

    #[test]
    fn a_reader_sees_what_the_writer_saved() -> Result<()> {
        let dir =
            tempfile::tempdir().map_err(|error| Error::ToSqlConversionFailure(error.into()))?;
        let path = dir.path().join("history.sqlite3");
        let mut writer = History::open(&path)?;
        writer.capture("first")?;
        let reader = History::open_reader(&path)?;
        let search = |reader: &History| {
            reader.quick_paste_search(ROOT_GROUP_ID, "", SearchOptions::default(), false, 10)
        };
        assert_eq!(search(&reader)?.len(), 1);
        writer.capture("second")?;
        assert_eq!(search(&reader)?[0].preview, "second");
        assert!(reader.0.execute("DELETE FROM Main", []).is_err());
        Ok(())
    }

    #[test]
    fn targets_search_the_selected_fields_and_limit_after_matching() -> Result<()> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        let id = history.save_clip_text(None, ROOT_GROUP_ID, "Heading", true)?;
        history.save_clip_text(Some(id), ROOT_GROUP_ID, "New body: Hidden Élan", false)?;
        history.set_quick_paste_text(id, "trigger")?;
        history.capture("Newer, unrelated text")?;

        let search =
            |query, options| history.quick_paste_search(ROOT_GROUP_ID, query, options, false, 1);
        let options = SearchOptions::default();
        let full_text = SearchOptions {
            description: false,
            full_text: true,
            ..options
        };
        let quick_paste = SearchOptions {
            description: false,
            quick_paste: true,
            ..options
        };
        assert!(search("élan", options)?.is_empty());
        assert_eq!(search("ÉLAN", full_text)?[0].id, id);
        assert_eq!(search("/f ÉLAN", options)?[0].id, id);
        assert!(search("trigger", full_text)?.is_empty());
        assert_eq!(search("trigger", quick_paste)?[0].id, id);
        assert_eq!(search("\\q trigger", options)?[0].id, id);
        assert_eq!(
            search(
                "Heading",
                SearchOptions {
                    description: false,
                    ..options
                }
            )?[0]
                .id,
            id
        );
        assert_eq!(
            search(
                "Heading",
                SearchOptions {
                    quick_paste: true,
                    full_text: true,
                    ..options
                }
            )?
            .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn matcher_modes_and_starred_scope_work_together() -> Result<()> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        let group = history.create_group("Examples", ROOT_GROUP_ID)?;
        let good = history.save_clip_rich(None, group, "Alpha one ABC9", None, None, true)?;
        let omitted =
            history.save_clip_rich(None, group, "Alpha one ABC8 (draft)", None, None, true)?;
        let root = history.save_clip_rich(None, ROOT_GROUP_ID, "Beta ABC0", None, None, true)?;
        for id in [good, omitted] {
            history.toggle_starred(id)?;
        }
        let search = |group, query, mode, stars| {
            Ok::<_, Error>(
                history
                    .quick_paste_search(
                        group,
                        query,
                        SearchOptions {
                            mode,
                            ..SearchOptions::default()
                        },
                        stars,
                        10,
                    )?
                    .into_iter()
                    .map(|clip| clip.id)
                    .collect::<Vec<_>>(),
            )
        };
        let pattern = r#""alpha one" AND A*C_ NOT draft OR Beta"#;
        assert!(search(ROOT_GROUP_ID, pattern, SearchMode::Contains, false)?.is_empty());
        assert_eq!(
            search(ROOT_GROUP_ID, pattern, SearchMode::Wildcard, false)?,
            [root, good]
        );
        assert_eq!(
            search(ROOT_GROUP_ID, pattern, SearchMode::Wildcard, true)?,
            [good]
        );
        assert_eq!(
            search(group, r"^alpha one abc\d$", SearchMode::Regex, false)?,
            [good]
        );
        assert!(search(group, "[", SearchMode::Regex, false).is_err());
        assert!(search(group, "OR", SearchMode::Wildcard, false)?.is_empty());
        assert_eq!(
            search(ROOT_GROUP_ID, "", SearchMode::Contains, true)?,
            [omitted, good]
        );
        Ok(())
    }
}
