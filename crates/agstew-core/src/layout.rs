use agstew_proto::{
    CardGridLayout, CardMoveTarget, PaneSlot, SessionColumn, SessionMoveTarget, TaskId,
};

/// Task card order: one flat sequence that the TUI wraps into as many rows as the terminal
/// width requires (1 row by default, flowing into row 2 only when it overflows).
///
/// `CardGridLayout` is kept for wire compatibility, but the daemon always normalizes it to a
/// single row (`rows = [order]`, `preferred_rows = 1`); visual rows are a pure TUI concern.
pub fn init_card_grid(steward_id: TaskId) -> CardGridLayout {
    CardGridLayout {
        rows: vec![vec![steward_id]],
        preferred_rows: 1,
    }
}

/// Flattened card order (row-major over any legacy multi-row grid).
pub fn card_order(grid: &CardGridLayout) -> Vec<TaskId> {
    grid.rows.iter().flatten().cloned().collect()
}

fn set_order(grid: &mut CardGridLayout, order: Vec<TaskId>) {
    grid.rows = vec![order];
    grid.preferred_rows = 1;
}

pub fn place_new_card(grid: &mut CardGridLayout, task_id: TaskId) {
    let mut order = card_order(grid);
    order.retain(|id| id != &task_id);
    order.push(task_id);
    set_order(grid, order);
}

pub fn remove_card_keep_preference(grid: &mut CardGridLayout, task_id: &str) -> Option<(usize, usize)> {
    let mut order = card_order(grid);
    let pos = order.iter().position(|id| id == task_id)?;
    order.remove(pos);
    set_order(grid, order);
    Some((0, pos))
}

/// Move a card within the flat order. `ToRow { index }` is the insertion position counted
/// *before* the card is removed (the `row` is ignored); `ToNewTopRow` / `ToNewBottomRow` map to
/// the start / end of the sequence.
pub fn move_card(grid: &mut CardGridLayout, task_id: TaskId, target: CardMoveTarget) {
    let mut order = card_order(grid);
    let old = order.iter().position(|id| id == &task_id);
    if let Some(i) = old {
        order.remove(i);
    }
    let insert_at = match target {
        CardMoveTarget::ToRow { index, .. } => match old {
            Some(i) if i < index => index - 1,
            _ => index,
        },
        CardMoveTarget::ToNewTopRow => 0,
        CardMoveTarget::ToNewBottomRow => usize::MAX,
    }
    .min(order.len());
    order.insert(insert_at, task_id);
    set_order(grid, order);
}

/// Apply relative size weights to the session track (see `RpcRequest::SetSessionWeights`).
pub fn set_session_weights(
    columns: &mut [SessionColumn],
    col_index: Option<usize>,
    weights: &[u16],
) -> Result<(), String> {
    let clamp = |w: u16| w.clamp(1, 10_000);
    match col_index {
        None => {
            if weights.len() != columns.len() {
                return Err(format!(
                    "expected {} column weights, got {}",
                    columns.len(),
                    weights.len()
                ));
            }
            for (col, w) in columns.iter_mut().zip(weights) {
                col.weight = clamp(*w);
            }
        }
        Some(c) => {
            let col = columns
                .get_mut(c)
                .ok_or_else(|| format!("session column {c} does not exist"))?;
            if weights.len() != col.panes.len() {
                return Err(format!(
                    "expected {} pane weights for column {c}, got {}",
                    col.panes.len(),
                    weights.len()
                ));
            }
            for (pane, w) in col.panes.iter_mut().zip(weights) {
                pane.weight = clamp(*w);
            }
        }
    }
    Ok(())
}

/// Lower session track: 1 horizontal track of columns, where each column contains
/// 1..M vertically stacked panes (`PaneSlot`).
pub fn is_task_pinned(columns: &[SessionColumn], task_id: &str) -> bool {
    columns
        .iter()
        .any(|col| col.panes.iter().any(|p| p.task_id == task_id))
}

pub fn pin_task_default(columns: &mut Vec<SessionColumn>, task_id: TaskId) {
    if is_task_pinned(columns, &task_id) {
        return;
    }
    // New pins land on the last page.
    let mut col = SessionColumn::new(vec![PaneSlot::new(task_id)]);
    col.page = columns.last().map_or(0, |c| c.page);
    col.weight = inserted_weight(columns.iter().filter(|c| c.page == col.page).map(|c| c.weight));
    columns.push(col);
}

pub fn unpin_task(columns: &mut Vec<SessionColumn>, task_id: &str) -> Option<(usize, usize)> {
    let mut found = None;
    for (c_idx, col) in columns.iter_mut().enumerate() {
        if let Some(p_idx) = col.panes.iter().position(|p| p.task_id == task_id) {
            col.panes.remove(p_idx);
            found = Some((c_idx, p_idx));
            break;
        }
    }
    columns.retain(|col| !col.panes.is_empty());
    normalize_pages(columns);
    found
}

/// Number of session pages (columns are kept sorted by dense page numbers).
pub fn page_count(columns: &[SessionColumn]) -> usize {
    columns.iter().map(|c| c.page as usize + 1).max().unwrap_or(0)
}

/// Keep columns sorted by page and renumber pages densely (`0..page_count`), dropping gaps
/// left by emptied pages.
pub fn normalize_pages(columns: &mut [SessionColumn]) {
    columns.sort_by_key(|c| c.page);
    let mut next = 0u32;
    let mut prev = None;
    for col in columns.iter_mut() {
        if prev != Some(col.page) {
            prev = Some(col.page);
            next += 1;
        }
        col.page = next - 1;
    }
}

/// Weight for a box inserted next to `siblings` (the other columns of its page, or the other
/// panes of its column): the narrowest/shortest sibling's weight. Because sizes are weight
/// ratios, the siblings then shrink proportionally to make room, keeping the ratios the user
/// set between them, and the new box comes out exactly as large as the smallest sibling.
/// With no siblings the box fills the row/column on its own (default weight).
pub fn inserted_weight(siblings: impl IntoIterator<Item = u16>) -> u16 {
    siblings
        .into_iter()
        .map(|w| w.clamp(1, 10_000))
        .min()
        .unwrap_or(100)
}

pub fn move_session(
    columns: &mut Vec<SessionColumn>,
    task_id: TaskId,
    target: SessionMoveTarget,
) {
    move_session_inner(columns, task_id, target);
    normalize_pages(columns);
}

fn move_session_inner(
    columns: &mut Vec<SessionColumn>,
    task_id: TaskId,
    target: SessionMoveTarget,
) {
    match target {
        SessionMoveTarget::InsertColumn { mut col_index } => {
            let mut removed_empty_col = None;
            for (c_idx, col) in columns.iter_mut().enumerate() {
                if let Some(p_idx) = col.panes.iter().position(|p| p.task_id == task_id) {
                    col.panes.remove(p_idx);
                    if col.panes.is_empty() {
                        removed_empty_col = Some(c_idx);
                    }
                    break;
                }
            }
            if let Some(empty_idx) = removed_empty_col {
                columns.remove(empty_idx);
                if empty_idx < col_index {
                    col_index = col_index.saturating_sub(1);
                }
            }
            let insert_at = col_index.min(columns.len());
            let page = columns
                .get(insert_at)
                .or_else(|| columns.last())
                .map_or(0, |c| c.page);
            let mut col = SessionColumn::new(vec![PaneSlot::new(task_id)]);
            col.page = page;
            col.weight = inserted_weight(columns.iter().filter(|c| c.page == page).map(|c| c.weight));
            columns.insert(insert_at, col);
        }
        SessionMoveTarget::InsertColumnInPage { page, index } => {
            // Page numbers refer to the layout *before* the move: remove without renumbering,
            // insert, then normalize (which also drops a page the task just vacated).
            let max_page = columns.iter().map(|c| c.page).max().map_or(0, |p| p + 1);
            if let Some(c_idx) = columns
                .iter()
                .position(|c| c.panes.iter().any(|p| p.task_id == task_id))
            {
                columns[c_idx].panes.retain(|p| p.task_id != task_id);
                if columns[c_idx].panes.is_empty() {
                    columns.remove(c_idx);
                }
            }
            let page = (page as u32).min(max_page);
            let same: Vec<usize> = columns
                .iter()
                .enumerate()
                .filter(|(_, c)| c.page == page)
                .map(|(i, _)| i)
                .collect();
            let pos = match same.get(index) {
                Some(&i) => i,
                None => match same.last() {
                    Some(&last) => last + 1,
                    None => columns
                        .iter()
                        .position(|c| c.page > page)
                        .unwrap_or(columns.len()),
                },
            };
            let mut col = SessionColumn::new(vec![PaneSlot::new(task_id)]);
            col.page = page;
            col.weight = inserted_weight(same.iter().map(|&i| columns[i].weight));
            columns.insert(pos, col);
        }
        SessionMoveTarget::SplitInColumn {
            col_index,
            pane_index,
        } => {
            if columns.is_empty() || col_index >= columns.len() {
                unpin_task(columns, &task_id);
                pin_task_default(columns, task_id);
                return;
            }

            let mut old_loc = None;
            for (c_idx, col) in columns.iter().enumerate() {
                if let Some(p_idx) = col.panes.iter().position(|p| p.task_id == task_id) {
                    old_loc = Some((c_idx, p_idx));
                    break;
                }
            }

            match old_loc {
                Some((old_c, old_p)) if old_c == col_index => {
                    let panes = &mut columns[col_index].panes;
                    let slot = panes.remove(old_p);
                    let adj = if old_p < pane_index {
                        pane_index.saturating_sub(1)
                    } else {
                        pane_index
                    };
                    let insert_at = adj.min(panes.len());
                    panes.insert(insert_at, slot);
                }
                Some((old_c, old_p)) => {
                    let mut slot = columns[old_c].panes.remove(old_p);
                    let panes = &mut columns[col_index].panes;
                    slot.weight = inserted_weight(panes.iter().map(|p| p.weight));
                    let insert_at = pane_index.min(panes.len());
                    panes.insert(insert_at, slot);
                    columns.retain(|c| !c.panes.is_empty());
                }
                None => {
                    let panes = &mut columns[col_index].panes;
                    let mut slot = PaneSlot::new(task_id);
                    slot.weight = inserted_weight(panes.iter().map(|p| p.weight));
                    let insert_at = pane_index.min(panes.len());
                    panes.insert(insert_at, slot);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_order_is_one_flat_sequence() {
        let mut grid = init_card_grid("t1".into());
        assert_eq!(grid.rows, vec![vec!["t1"]]);
        place_new_card(&mut grid, "t2".into());
        place_new_card(&mut grid, "t3".into());
        place_new_card(&mut grid, "t4".into());
        assert_eq!(card_order(&grid), vec!["t1", "t2", "t3", "t4"]);

        // Move t2 to after t3 (insertion index counted before removal).
        move_card(&mut grid, "t2".into(), CardMoveTarget::ToRow { row: 0, index: 3 });
        assert_eq!(card_order(&grid), vec!["t1", "t3", "t2", "t4"]);
        // Move t4 to the front; legacy new-row targets map to start / end.
        move_card(&mut grid, "t4".into(), CardMoveTarget::ToRow { row: 1, index: 0 });
        assert_eq!(card_order(&grid), vec!["t4", "t1", "t3", "t2"]);
        move_card(&mut grid, "t4".into(), CardMoveTarget::ToNewBottomRow);
        assert_eq!(card_order(&grid), vec!["t1", "t3", "t2", "t4"]);

        // Legacy multi-row grids are flattened on the next mutation.
        grid.rows = vec![vec!["t1".into()], vec!["t3".into(), "t2".into()]];
        place_new_card(&mut grid, "t5".into());
        assert_eq!(grid.rows, vec![vec!["t1", "t3", "t2", "t5"]]);
        assert_eq!(grid.preferred_rows, 1);
        assert_eq!(remove_card_keep_preference(&mut grid, "t3"), Some((0, 1)));
        assert_eq!(card_order(&grid), vec!["t1", "t2", "t5"]);
    }

    #[test]
    fn session_pages_insert_move_and_normalize() {
        let mut cols = Vec::new();
        pin_task_default(&mut cols, "t1".into());
        pin_task_default(&mut cols, "t2".into());
        // Drag t2 into the "new page" slot.
        move_session(&mut cols, "t2".into(), SessionMoveTarget::InsertColumnInPage { page: 1, index: 0 });
        assert_eq!(page_count(&cols), 2);
        assert_eq!((cols[1].panes[0].task_id.as_str(), cols[1].page), ("t2", 1));
        // New pins go to the last page; InsertColumn joins the page of the column it precedes.
        pin_task_default(&mut cols, "t3".into());
        assert_eq!(cols[2].page, 1);
        move_session(&mut cols, "t4".into(), SessionMoveTarget::InsertColumn { col_index: 1 });
        assert_eq!((cols[1].panes[0].task_id.as_str(), cols[1].page), ("t4", 1));
        // Put t3 first on page 0, then empty page 1 except t4... move t2 and t4 to page 0.
        move_session(&mut cols, "t3".into(), SessionMoveTarget::InsertColumnInPage { page: 0, index: 0 });
        assert_eq!(cols[0].panes[0].task_id, "t3");
        move_session(&mut cols, "t2".into(), SessionMoveTarget::InsertColumnInPage { page: 0, index: 9 });
        move_session(&mut cols, "t4".into(), SessionMoveTarget::SplitInColumn { col_index: 0, pane_index: 1 });
        // Page 1 emptied -> pages renumbered densely.
        assert_eq!(page_count(&cols), 1);
        assert!(cols.iter().all(|c| c.page == 0));
        let order: Vec<&str> = cols.iter().map(|c| c.panes[0].task_id.as_str()).collect();
        assert_eq!(order, vec!["t3", "t1", "t2"]);
    }

    #[test]
    fn session_weights_apply_to_columns_and_split_panes() {
        let mut cols = Vec::new();
        pin_task_default(&mut cols, "t1".into());
        pin_task_default(&mut cols, "t2".into());
        move_session(
            &mut cols,
            "t3".into(),
            SessionMoveTarget::SplitInColumn {
                col_index: 1,
                pane_index: 1,
            },
        );
        set_session_weights(&mut cols, None, &[150, 50]).unwrap();
        assert_eq!((cols[0].weight, cols[1].weight), (150, 50));
        set_session_weights(&mut cols, Some(1), &[30, 0]).unwrap();
        assert_eq!((cols[1].panes[0].weight, cols[1].panes[1].weight), (30, 1));
        assert!(set_session_weights(&mut cols, None, &[1]).is_err());
        assert!(set_session_weights(&mut cols, Some(5), &[1]).is_err());
    }

    #[test]
    fn session_columns_support_single_row_vertical_split_and_drag_reorder() {
        let mut cols = Vec::new();
        pin_task_default(&mut cols, "t1".into());
        pin_task_default(&mut cols, "t2".into());
        pin_task_default(&mut cols, "t3".into());
        assert_eq!(cols.len(), 3);

        // Drag t3 into column 1 below t2 (vertical split!)
        move_session(
            &mut cols,
            "t3".into(),
            SessionMoveTarget::SplitInColumn {
                col_index: 1,
                pane_index: 1,
            },
        );
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].panes[0].task_id, "t1");
        assert_eq!(
            cols[1]
                .panes
                .iter()
                .map(|p| p.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t2", "t3"]
        );

        // Reorder within vertical split: move t3 above t2
        move_session(
            &mut cols,
            "t3".into(),
            SessionMoveTarget::SplitInColumn {
                col_index: 1,
                pane_index: 0,
            },
        );
        assert_eq!(
            cols[1]
                .panes
                .iter()
                .map(|p| p.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t3", "t2"]
        );

        // Drag t1 (sole pane of col 0) into col 1 below t2!
        move_session(
            &mut cols,
            "t1".into(),
            SessionMoveTarget::SplitInColumn {
                col_index: 1,
                pane_index: 2,
            },
        );
        assert_eq!(cols.len(), 1);
        assert_eq!(
            cols[0]
                .panes
                .iter()
                .map(|p| p.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t3", "t2", "t1"]
        );

        // Drag t1 back out to left-most standalone column!
        move_session(
            &mut cols,
            "t1".into(),
            SessionMoveTarget::InsertColumn { col_index: 0 },
        );
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].panes[0].task_id, "t1");
        assert_eq!(cols[1].panes.len(), 2);
    }

    fn weights(cols: &[SessionColumn]) -> Vec<(String, u16)> {
        cols.iter().map(|c| (c.panes[0].task_id.clone(), c.weight)).collect()
    }

    #[test]
    fn inserted_column_takes_the_narrowest_width_and_keeps_ratios() {
        // Equal widths: the new column is as wide as the others (1/3 each).
        let mut cols = Vec::new();
        pin_task_default(&mut cols, "a".into());
        pin_task_default(&mut cols, "b".into());
        move_session(&mut cols, "n".into(), SessionMoveTarget::InsertColumn { col_index: 1 });
        assert_eq!(weights(&cols), vec![("a".into(), 100), ("n".into(), 100), ("b".into(), 100)]);

        // User-tuned ratios (renormalized to ~10000 by a resize drag): the new column copies the
        // narrowest, the others keep their 6:3:1 ratio.
        let mut cols = Vec::new();
        for t in ["a", "b", "c"] {
            pin_task_default(&mut cols, t.into());
        }
        set_session_weights(&mut cols, None, &[6000, 3000, 1000]).unwrap();
        move_session(&mut cols, "n".into(), SessionMoveTarget::InsertColumnInPage { page: 0, index: 0 });
        assert_eq!(cols[0].weight, 1000);
        assert_eq!(cols[1..].iter().map(|c| c.weight).collect::<Vec<_>>(), vec![6000, 3000, 1000]);
        // A column dragged in from a split keeps no stale tiny weight.
        let mut cols = Vec::new();
        pin_task_default(&mut cols, "a".into());
        pin_task_default(&mut cols, "b".into());
        set_session_weights(&mut cols, None, &[9000, 1000]).unwrap();
        move_session(&mut cols, "x".into(), SessionMoveTarget::SplitInColumn { col_index: 0, pane_index: 1 });
        set_session_weights(&mut cols, Some(0), &[9900, 100]).unwrap();
        move_session(&mut cols, "x".into(), SessionMoveTarget::InsertColumn { col_index: 2 });
        assert_eq!(cols[2].weight, 1000, "copies the narrowest column, not its old pane weight");
    }

    #[test]
    fn inserted_pane_takes_the_shortest_height_and_single_box_halves() {
        // Single box: the newcomer gets the same weight -> a 50/50 split.
        let mut cols = Vec::new();
        pin_task_default(&mut cols, "a".into());
        set_session_weights(&mut cols, Some(0), &[7777]).unwrap();
        move_session(&mut cols, "n".into(), SessionMoveTarget::SplitInColumn { col_index: 0, pane_index: 1 });
        let w: Vec<u16> = cols[0].panes.iter().map(|p| p.weight).collect();
        assert_eq!(w, vec![7777, 7777]);
        // Tuned heights 2:1 -> newcomer copies the shortest; the others keep 2:1.
        set_session_weights(&mut cols, Some(0), &[6000, 3000]).unwrap();
        move_session(&mut cols, "m".into(), SessionMoveTarget::SplitInColumn { col_index: 0, pane_index: 0 });
        let w: Vec<u16> = cols[0].panes.iter().map(|p| p.weight).collect();
        assert_eq!(w, vec![3000, 6000, 3000]);
        // Removing a pane leaves the rest at their ratios (they grow proportionally).
        unpin_task(&mut cols, "m");
        let w: Vec<u16> = cols[0].panes.iter().map(|p| p.weight).collect();
        assert_eq!(w, vec![6000, 3000]);
        // Reordering within the same column is not a resize.
        move_session(&mut cols, "n".into(), SessionMoveTarget::SplitInColumn { col_index: 0, pane_index: 0 });
        let w: Vec<(String, u16)> = cols[0].panes.iter().map(|p| (p.task_id.clone(), p.weight)).collect();
        assert_eq!(w, vec![("n".into(), 3000), ("a".into(), 6000)]);
    }

}
