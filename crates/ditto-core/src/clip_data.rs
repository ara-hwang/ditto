//! Delete Clip Data: finds the stored clipboard formats of clips by title,
//! date and format, and deletes them, as original Ditto's dialog does. A
//! clip left with no formats is deleted too.

use std::fmt;

use rusqlite::{Result, ToSql, params_from_iter};

use crate::History;

/// A calendar day, as typed in the dialog (`YYYY-MM-DD`).
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Date {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Date {
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().splitn(3, '-');
        let year = parts.next()?.parse().ok()?;
        let month = parts.next()?.parse().ok()?;
        let day = parts.next()?.parse().ok()?;
        let date = Self { year, month, day };
        ((1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && (1..=date.days_in_month()).contains(&day))
        .then_some(date)
    }

    fn days_in_month(self) -> u32 {
        match self.month {
            2 if self.year % 4 == 0 && (self.year % 100 != 0 || self.year % 400 == 0) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        }
    }

    /// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
    pub fn days_since_epoch(self) -> i64 {
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let month = i64::from(self.month);
        let day_of_year =
            (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }

    pub fn from_days_since_epoch(days: i64) -> Self {
        let days = days + 719_468;
        let era = days.div_euclid(146_097);
        let day_of_era = days - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let mp = (5 * day_of_year + 2) / 153;
        let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = (year_of_era + era * 400 + i64::from(month <= 2)) as i32;
        Self { year, month, day }
    }

    pub fn add_days(self, days: i64) -> Self {
        Self::from_days_since_epoch(self.days_since_epoch() + days)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Which stored formats Delete Clip Data works on. Empty parts match all.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClipDataFilter {
    /// Part of the clip's title, ignoring case.
    pub title: Option<String>,
    /// Unix seconds, start included and end excluded, of the clip's date
    /// (when it was copied or last pasted).
    pub dates: Option<(i64, i64)>,
    /// Exact clipboard format name, like `CF_UNICODETEXT` or `PNG`.
    pub format: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipDataItem {
    pub clip_id: i64,
    pub title: String,
    pub date: i64,
    pub format: String,
    pub size: i64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClipDataTotals {
    /// Stored formats that match.
    pub items: i64,
    /// Bytes they hold.
    pub bytes: i64,
    /// Clips they belong to.
    pub clips: i64,
}

impl ClipDataFilter {
    fn where_clause(&self) -> (String, Vec<Box<dyn ToSql>>) {
        let mut sql = String::from("Main.bIsGroup = 0");
        let mut values: Vec<Box<dyn ToSql>> = Vec::new();
        if let Some(title) = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            let escaped = title
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            values.push(Box::new(format!("%{escaped}%")));
            sql.push_str(&format!(
                " AND Main.mText LIKE ?{} ESCAPE '\\'",
                values.len()
            ));
        }
        if let Some((start, end)) = self.dates {
            values.push(Box::new(start));
            values.push(Box::new(end));
            sql.push_str(&format!(
                " AND Main.lDate >= ?{} AND Main.lDate < ?{}",
                values.len() - 1,
                values.len()
            ));
        }
        if let Some(format) = self.format.as_deref().filter(|f| !f.is_empty()) {
            values.push(Box::new(format.to_owned()));
            sql.push_str(&format!(" AND Data.strClipBoardFormat = ?{}", values.len()));
        }
        (sql, values)
    }
}

impl History {
    /// Every stored clipboard format name, for the dialog's format list.
    pub fn clip_data_formats(&self) -> Result<Vec<String>> {
        let mut statement = self
            .0
            .prepare("SELECT DISTINCT strClipBoardFormat FROM Data ORDER BY strClipBoardFormat")?;
        statement.query_map([], |row| row.get(0))?.collect()
    }

    /// The totals of what `filter` matches and its `limit` biggest items.
    pub fn find_clip_data(
        &self,
        filter: &ClipDataFilter,
        limit: u32,
    ) -> Result<(ClipDataTotals, Vec<ClipDataItem>)> {
        let (clause, values) = filter.where_clause();
        let from = format!("FROM Data INNER JOIN Main ON Main.lID = Data.lParentID WHERE {clause}");
        let totals = self.0.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(length(Data.ooData)), 0),
                        COUNT(DISTINCT Data.lParentID) {from}"
            ),
            params_from_iter(values.iter()),
            |row| {
                Ok(ClipDataTotals {
                    items: row.get(0)?,
                    bytes: row.get(1)?,
                    clips: row.get(2)?,
                })
            },
        )?;
        let mut statement = self.0.prepare(&format!(
            "SELECT Main.lID, Main.mText, Main.lDate, Data.strClipBoardFormat,
                    length(Data.ooData) {from}
             ORDER BY length(Data.ooData) DESC, Main.lID LIMIT {limit}"
        ))?;
        let items = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok(ClipDataItem {
                    clip_id: row.get(0)?,
                    title: row.get(1)?,
                    date: row.get(2)?,
                    format: row.get(3)?,
                    size: row.get(4)?,
                })
            })?
            .collect::<Result<_>>()?;
        Ok((totals, items))
    }

    /// Deletes what `filter` matches, then every clip it left with no
    /// formats. Returns what was deleted.
    pub fn delete_clip_data(&mut self, filter: &ClipDataFilter) -> Result<ClipDataTotals> {
        let (clause, values) = filter.where_clause();
        let transaction = self.0.transaction()?;
        let totals = transaction.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(length(Data.ooData)), 0),
                        COUNT(DISTINCT Data.lParentID)
                 FROM Data INNER JOIN Main ON Main.lID = Data.lParentID WHERE {clause}"
            ),
            params_from_iter(values.iter()),
            |row| {
                Ok(ClipDataTotals {
                    items: row.get(0)?,
                    bytes: row.get(1)?,
                    clips: row.get(2)?,
                })
            },
        )?;
        transaction.execute(
            &format!(
                "DELETE FROM Data WHERE rowid IN (
                     SELECT Data.rowid FROM Data
                     INNER JOIN Main ON Main.lID = Data.lParentID WHERE {clause})"
            ),
            params_from_iter(values.iter()),
        )?;
        transaction.execute(
            "DELETE FROM Main WHERE bIsGroup = 0
             AND NOT EXISTS (SELECT 1 FROM Data WHERE Data.lParentID = Main.lID)",
            [],
        )?;
        transaction.commit()?;
        self.1 = None;
        Ok(totals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn dates_parse_and_count_days() {
        let date = Date::parse("2026-12-18").unwrap();
        assert_eq!(date.to_string(), "2026-12-18");
        assert_eq!(date.days_since_epoch(), 20_805);
        assert_eq!(Date::from_days_since_epoch(20_805), date);
        assert_eq!(date.add_days(14).to_string(), "2027-01-01");
        assert_eq!(
            Date::parse("2024-02-29")
                .map(|d| d.add_days(1).to_string())
                .as_deref(),
            Some("2024-03-01")
        );
        for bad in [
            "",
            "2026-13-01",
            "2025-02-29",
            "2026-1",
            "x-1-1",
            "2026-04-31",
        ] {
            assert_eq!(Date::parse(bad), None, "{bad}");
        }
    }

    fn history() -> Result<(History, i64, i64, i64)> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        let mut capture = |text: &str| -> Result<i64> {
            history.capture(text)?;
            Ok(history.0.last_insert_rowid())
        };
        let old = capture("old note")?;
        let new = capture("new Note")?;
        let other = capture("unrelated")?;
        history
            .0
            .execute("UPDATE Main SET lDate = 1000 WHERE lID = ?1", [old])?;
        history.0.execute(
            "UPDATE Main SET lDate = 5000 WHERE lID IN (?1, ?2)",
            [new, other],
        )?;
        history
            .0
            .execute("INSERT INTO Data VALUES (?1, 'PNG', X'00112233')", [new])?;
        Ok((history, old, new, other))
    }

    #[test]
    fn finds_by_title_date_and_format() -> Result<()> {
        let (history, old, new, _) = history()?;
        let note = ClipDataFilter {
            title: Some("NOTE".into()),
            ..ClipDataFilter::default()
        };
        let (totals, items) = history.find_clip_data(&note, 10)?;
        assert_eq!((totals.items, totals.clips), (3, 2));
        assert!(items.iter().any(|item| item.format == "PNG"));
        assert!(items.windows(2).all(|pair| pair[0].size >= pair[1].size));
        let early = ClipDataFilter {
            dates: Some((0, 2000)),
            ..note.clone()
        };
        let (_, items) = history.find_clip_data(&early, 10)?;
        assert_eq!(items.iter().map(|i| i.clip_id).collect::<Vec<_>>(), [old]);
        let png = ClipDataFilter {
            format: Some("PNG".into()),
            ..ClipDataFilter::default()
        };
        let (totals, items) = history.find_clip_data(&png, 10)?;
        assert_eq!((totals.items, totals.bytes), (1, 4));
        assert_eq!(items[0].clip_id, new);
        // LIKE wildcards in the title are matched as text.
        let percent = ClipDataFilter {
            title: Some("%".into()),
            ..ClipDataFilter::default()
        };
        assert_eq!(history.find_clip_data(&percent, 10)?.0.items, 0);
        Ok(())
    }

    #[test]
    fn deleting_a_format_keeps_the_clip_until_its_last_format_goes() -> Result<()> {
        let (mut history, old, new, other) = history()?;
        let png = ClipDataFilter {
            format: Some("PNG".into()),
            ..ClipDataFilter::default()
        };
        assert_eq!(history.delete_clip_data(&png)?.items, 1);
        assert_eq!(history.text(new)?.as_deref(), Some("new Note"));
        let early = ClipDataFilter {
            dates: Some((0, 2000)),
            ..ClipDataFilter::default()
        };
        let deleted = history.delete_clip_data(&early)?;
        assert_eq!((deleted.items, deleted.clips), (1, 1));
        assert_eq!(history.text(old)?, None);
        assert_eq!(history.text(other)?.as_deref(), Some("unrelated"));
        Ok(())
    }

    #[test]
    fn groups_are_never_deleted() -> Result<()> {
        let (mut history, ..) = history()?;
        let group = history.create_group("Work", crate::ROOT_GROUP_ID)?;
        history.delete_clip_data(&ClipDataFilter::default())?;
        assert!(history.group(group)?.is_some());
        assert_eq!(history.saved_counts()?, (0, 0));
        Ok(())
    }
}
