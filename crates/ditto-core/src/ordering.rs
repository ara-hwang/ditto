use std::collections::HashSet;

use rusqlite::{Result, params};

use crate::{History, ROOT_GROUP_ID, sticky_column};

#[derive(Clone, Copy)]
pub enum ClipOrder {
    Top,
    Up,
    Down,
    Bottom,
}

#[derive(Clone, Copy)]
pub enum StickyOrder {
    Top,
    Bottom,
    ReplaceTop,
    Remove,
}

pub(super) fn order_column(group: i64) -> &'static str {
    if group == ROOT_GROUP_ID {
        "clipOrder"
    } else {
        "clipGroupOrder"
    }
}

impl History {
    pub fn reorder_clips(&mut self, ids: &[i64], group: i64, change: ClipOrder) -> Result<()> {
        let sticky = sticky_column(group)?;
        let order = order_column(group);
        let selected: HashSet<_> = ids.iter().copied().collect();
        let tx = self.0.transaction()?;
        let unpinned = format!("AND {sticky} IS NULL");
        let pinned = format!("AND {sticky} IS NOT NULL");
        let tiers: &[(&str, &str)] = match change {
            ClipOrder::Up | ClipOrder::Down => &[(order, &unpinned), (sticky, &pinned)],
            ClipOrder::Top | ClipOrder::Bottom => &[(order, "")],
        };
        for &(column, filter) in tiers {
            let read_rows = || {
                tx.prepare(&format!(
                    "SELECT lID, {column} FROM Main
                     WHERE bIsGroup = 0 AND (?1 = ?2 OR lParentID = ?1) {filter}
                     ORDER BY {column} DESC, lID DESC"
                ))?
                .query_map(params![group, ROOT_GROUP_ID], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?))
                })?
                .collect::<Result<Vec<_>>>()
            };
            let mut rows = read_rows()?;
            let mut reordered: Vec<_> = rows.iter().map(|&(id, _)| id).collect();
            match change {
                ClipOrder::Top | ClipOrder::Bottom => {
                    let selected_first = matches!(change, ClipOrder::Top);
                    reordered.sort_by_key(|id| selected.contains(id) != selected_first);
                }
                ClipOrder::Up => {
                    for i in 1..reordered.len() {
                        if selected.contains(&reordered[i]) && !selected.contains(&reordered[i - 1])
                        {
                            reordered.swap(i - 1, i);
                        }
                    }
                }
                ClipOrder::Down => {
                    for i in (1..reordered.len()).rev() {
                        if selected.contains(&reordered[i - 1]) && !selected.contains(&reordered[i])
                        {
                            reordered.swap(i - 1, i);
                        }
                    }
                }
            }
            if reordered.iter().copied().eq(rows.iter().map(|&(id, _)| id)) {
                continue;
            }
            let mut update =
                tx.prepare(&format!("UPDATE Main SET {column} = ?2 WHERE lID = ?1"))?;
            let mut ties = rows.windows(2).any(|pair| pair[0].1 == pair[1].1);
            if ties && column == order {
                reset_order(&tx, group, order)?;
                rows = read_rows()?;
                ties = false;
            }
            for (index, id) in reordered.into_iter().enumerate() {
                let (old_id, rank) = rows[index];
                if ties {
                    update.execute(params![id, (rows.len() - index) as i64])?;
                } else if id != old_id {
                    update.execute(params![id, rank])?;
                }
            }
        }
        tx.commit()
    }

    pub fn change_sticky(&mut self, ids: &[i64], group: i64, change: StickyOrder) -> Result<usize> {
        let column = sticky_column(group)?;
        let tx = self.0.transaction()?;
        let scope = "bIsGroup = 0 AND (?1 = ?2 OR lParentID = ?1)";
        if matches!(change, StickyOrder::ReplaceTop) && !ids.is_empty() {
            tx.execute(
                &format!(
                    "UPDATE Main SET {column} = NULL WHERE lID = (
                         SELECT lID FROM Main WHERE {scope} AND {column} IS NOT NULL
                         ORDER BY {column} DESC, lID DESC LIMIT 1
                     )"
                ),
                params![group, ROOT_GROUP_ID],
            )?;
        }
        let value = match change {
            StickyOrder::Remove => "NULL".into(),
            StickyOrder::Top | StickyOrder::ReplaceTop => {
                format!("(SELECT COALESCE(MAX({column}), 0) + 1 FROM Main WHERE {scope})")
            }
            StickyOrder::Bottom => {
                format!("(SELECT COALESCE(MIN({column}), 0) - 1 FROM Main WHERE {scope})")
            }
        };
        let mut statement = tx.prepare(&format!(
            "UPDATE Main SET {column} = {value} WHERE {scope} AND lID = ?3"
        ))?;
        let mut changed = 0;
        if matches!(change, StickyOrder::Bottom) {
            for id in ids {
                changed += statement.execute(params![group, ROOT_GROUP_ID, id])?;
            }
        } else {
            for id in ids.iter().rev() {
                changed += statement.execute(params![group, ROOT_GROUP_ID, id])?;
            }
        }
        drop(statement);
        if changed != 0 {
            tx.commit()?;
        }
        Ok(changed)
    }

    pub fn reset_clip_order(&mut self, group: i64) -> Result<()> {
        sticky_column(group)?;
        reset_order(&self.0, group, order_column(group))
    }
}

fn reset_order(connection: &rusqlite::Connection, group: i64, column: &str) -> Result<()> {
    connection.execute(
        &format!(
            "WITH ranked AS MATERIALIZED (
                 SELECT lID, ROW_NUMBER() OVER (ORDER BY {column}, lID) AS rank
                 FROM Main WHERE ?1 = ?2 OR lParentID = ?1
             )
             UPDATE Main SET {column} = ranked.rank FROM ranked WHERE Main.lID = ranked.lID"
        ),
        params![group, ROOT_GROUP_ID],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(history: &History, group: i64, query: &str) -> Result<Vec<i64>> {
        Ok(history
            .search_in_group(group, query, 100)?
            .into_iter()
            .filter(|row| !row.is_group)
            .map(|row| row.id)
            .collect())
    }

    #[test]
    fn reorder_selected_clips_and_paste_in_the_current_order_scope() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("work", ROOT_GROUP_ID)?;
        let mut clips = Vec::new();
        for label in ["shared a", "shared b", "shared c", "shared d"] {
            clips.push(history.save_clip_text(None, group, label, true)?);
        }
        let [a, b, c, d] = clips[..] else {
            unreachable!()
        };
        history.reorder_clips(&[b, a], group, ClipOrder::Up)?;
        assert_eq!(ids(&history, group, "")?, [d, b, a, c]);
        history.reorder_clips(&[b, a], group, ClipOrder::Down)?;
        assert_eq!(ids(&history, group, "")?, [d, c, b, a]);
        history.reorder_clips(&[b, a], group, ClipOrder::Top)?;
        assert_eq!(history.clip_at_position(group, 0)?, Some(b));
        assert_eq!(ids(&history, group, "")?, [b, a, d, c]);
        history.reorder_clips(&[d], ROOT_GROUP_ID, ClipOrder::Bottom)?;
        assert_eq!(ids(&history, ROOT_GROUP_ID, "shared")?, [c, b, a, d]);
        history.bump_pasted_clips_in_group(&[c], group)?;
        assert_eq!(ids(&history, group, "")?, [c, b, a, d]);
        history.reorder_clips(&[a], group, ClipOrder::Bottom)?;
        assert_eq!(ids(&history, group, "")?, [c, b, d, a]);
        assert_eq!(ids(&history, ROOT_GROUP_ID, "shared")?, [c, b, a, d]);
        Ok(())
    }

    #[test]
    fn batch_moves_are_atomic_and_preserve_destination_order() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let first = history.create_group("work", ROOT_GROUP_ID)?;
        let second = history.create_group("home", ROOT_GROUP_ID)?;
        let a = history.save_clip_text(None, first, "shared a", true)?;
        let b = history.save_clip_text(None, first, "shared b", true)?;
        let c = history.save_clip_text(None, second, "shared c", true)?;
        history.change_sticky(&[b], first, StickyOrder::Top)?;
        assert!(!history.move_entries_to_group(&[999, b, a], second)?);
        assert_eq!(ids(&history, first, "")?, [b, a]);
        assert!(history.move_entries_to_group(&[b, a], second)?);
        assert!(ids(&history, first, "")?.is_empty());
        assert_eq!(ids(&history, second, "")?, [b, a, c]);
        assert!(!history.search_in_group(second, "", 10)?[0].is_sticky);
        assert!(history.move_entries_to_group(&[a, c], ROOT_GROUP_ID)?);
        assert_eq!(ids(&history, ROOT_GROUP_ID, "")?, [c, a]);
        assert!(
            history
                .create_group_with_entries("missing", first, &[999])
                .is_err()
        );
        let nested = history.create_group_with_entries("nested", first, &[c, a])?;
        assert_eq!(history.group(nested)?.unwrap().parent_id, first);
        assert_eq!(ids(&history, nested, "")?, [c, a]);
        assert_eq!(history.list_groups()?.len(), 3);
        Ok(())
    }

    #[test]
    fn group_accepts_independent_open_and_move_hotkeys_and_group_capture() -> Result<()> {
        use crate::{ClipShortcut, Format, Formats, Hotkey, HotkeyModifiers};
        let mut history = History::open(":memory:")?;
        let group = history.create_group("work", ROOT_GROUP_ID)?;
        let shortcut = |key, global| ClipShortcut {
            hotkey: Hotkey {
                vk: u16::from(key),
                modifiers: HotkeyModifiers {
                    ctrl: true,
                    ..Default::default()
                },
            },
            global,
        };
        let open = shortcut(b'J', false);
        let move_to_group = shortcut(b'K', true);
        assert!(history.set_clip_shortcut(group, Some(open))?);
        assert!(history.set_entry_shortcut(group, Some(move_to_group), true)?);
        assert_eq!(history.clip_for_local_shortcut(open.hotkey)?, Some(group));
        assert_eq!(
            history.entry_shortcuts(true, true)?,
            [(group, move_to_group.hotkey)]
        );
        let formats = Formats::from([(Format::UnicodeText, b"captured".to_vec())]);
        history.capture_into_group(group, &formats, "captured", None)?;
        assert_eq!(
            history.search_in_group(group, "", 10)?[0].preview,
            "captured"
        );
        assert!(
            history
                .capture_into_group(999, &formats, "invalid", None)
                .is_err()
        );
        assert!(ids(&history, ROOT_GROUP_ID, "")?.is_empty());
        assert!(history.delete_group(group)?);
        assert!(history.entry_shortcuts(true, true)?.is_empty());
        Ok(())
    }

    #[test]
    fn sticky_order_and_reset_keep_independent_scopes() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("work", ROOT_GROUP_ID)?;
        let a = history.save_clip_text(None, group, "shared a", true)?;
        let b = history.save_clip_text(None, group, "shared b", true)?;
        let c = history.save_clip_text(None, group, "shared c", true)?;
        history.change_sticky(&[a], ROOT_GROUP_ID, StickyOrder::Top)?;
        history.change_sticky(&[a], group, StickyOrder::Top)?;
        history.change_sticky(&[b], group, StickyOrder::Bottom)?;
        assert_eq!(ids(&history, group, "")?, [a, b, c]);
        history.reorder_clips(&[b], group, ClipOrder::Up)?;
        assert_eq!(ids(&history, group, "")?, [b, a, c]);
        assert_eq!(
            history.change_sticky(&[999], group, StickyOrder::ReplaceTop)?,
            0
        );
        assert_eq!(ids(&history, group, "")?, [b, a, c]);
        history.change_sticky(&[c], group, StickyOrder::ReplaceTop)?;
        assert_eq!(ids(&history, group, "")?, [c, a, b]);
        history
            .0
            .execute("UPDATE Main SET clipGroupOrder = 10 * clipGroupOrder", [])?;
        history.reset_clip_order(group)?;
        assert_eq!(ids(&history, group, "")?, [c, a, b]);
        let orders = history.0.query_row(
            "SELECT clipOrder, clipGroupOrder FROM Main WHERE lID = ?1",
            [c],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        assert_eq!(orders, (4, 3));
        assert_eq!(ids(&history, ROOT_GROUP_ID, "shared")?, [a, c, b]);
        history.reset_clip_order(ROOT_GROUP_ID)?;
        assert_eq!(ids(&history, group, "")?, [c, a, b]);
        Ok(())
    }
}
