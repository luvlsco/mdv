use super::{
    ANSI_REGEX, Cow, IncrementalPreview, IncrementalSearchOpts, Regex, SearchOpts, SearchRange,
    Write, display, highlight_search_matches, screen,
};

pub fn search_ranges(line: &str, query: &Regex) -> Vec<SearchRange> {
    let stripped = ANSI_REGEX.replace_all(line, "");
    query
        .find_iter(&stripped)
        .map(|matched| {
            let start = stripped[..matched.start()].chars().count();
            let end = start + stripped[matched.start()..matched.end()].chars().count();
            SearchRange { start, end }
        })
        .collect()
}

/// Snapshot cap for candidate sets kept for backspace: above this
/// many offsets a backspace simply rescans instead of keeping a copy.
const SNAPSHOT_LIMIT: usize = 1_000_000;

/// Whether `query` contains no regex metacharacters, so it can be
/// treated as a literal (and narrowed incrementally while typing).
fn is_literal_query(query: &str) -> bool {
    !query.chars().any(|c| {
        matches!(
            c,
            '\\' | '.' | '[' | ']' | '{' | '}' | '(' | ')' | '*' | '+' | '?' | '^' | '$' | '|'
        )
    })
}

/// Byte offset of the start of every logical line in `text`, plus
/// whether it contains any escape byte (ESC or the C1 CSI byte,
/// conservatively) — such texts keep the legacy preview scan.
fn compute_line_offsets(text: &str) -> (Vec<u32>, bool) {
    let bytes = text.as_bytes();
    let mut offsets = vec![0u32];
    let mut has_escapes = false;
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'\n' if index + 1 < bytes.len() => {
                offsets.push(u32::try_from(index + 1).unwrap_or(u32::MAX));
            }
            0x1b | 0x9b => has_escapes = true,
            _ => {}
        }
    }
    (offsets, has_escapes)
}

/// Line index containing byte `offset`, from `compute_line_offsets`.
fn offset_line(line_offsets: &[u32], offset: u32) -> usize {
    line_offsets
        .partition_point(|&start| start <= offset)
        .saturating_sub(1)
}

/// One contiguous scan collecting match start offsets. `None` means
/// the pattern can match empty, which the candidate jump cannot
/// represent; callers fall back to the legacy per-line scan.
fn scan_candidate_offsets(text: &str, query: &str) -> Option<Vec<u32>> {
    let literal = is_literal_query(query);
    let insensitive = !query.chars().any(char::is_uppercase);
    let pattern = if literal {
        regex::escape(query)
    } else {
        query.to_owned()
    };
    let mut builder = regex::bytes::RegexBuilder::new(&pattern);
    builder.case_insensitive(insensitive);
    let regex = builder.build().ok()?;
    let mut offsets = Vec::new();
    for matched in regex.find_iter(text.as_bytes()) {
        if matched.start() == matched.end() {
            return None;
        }
        offsets.push(u32::try_from(matched.start()).unwrap_or(u32::MAX));
    }
    Some(offsets)
}

/// Brings `so`'s candidate set in sync with `so.string` after a query
/// edit. Appending a literal ASCII character filters the previous
/// set in place; backspace pops a snapshot when one was kept; every
/// other edit rescans once. Texts containing escape characters use
/// the legacy per-line scan (matches can span escapes there).
#[allow(clippy::too_many_lines)]
pub(super) fn update_candidates(so: &mut SearchOpts) {
    if so.compiled_regex.is_none() {
        return;
    }
    let query = so.string.clone();
    if query.is_empty() {
        so.candidate_query.clear();
        so.candidate_offsets.clear();
        so.candidate_snapshots.clear();
        so.candidates_legacy = false;
        return;
    }
    if query == so.candidate_query {
        return;
    }
    if so.line_offsets.is_none() {
        let text = &so
            .incremental_search_options
            .as_ref()
            .map_or("", |iso| iso.screen.orig_text.as_str());
        let (offsets, has_escapes) = compute_line_offsets(text);
        so.line_offsets = Some(offsets);
        so.candidates_text_escapes = has_escapes;
    }
    if so.candidates_text_escapes {
        so.candidates_legacy = true;
        so.candidate_offsets.clear();
        so.candidate_snapshots.clear();
        so.candidate_query = query;
        return;
    }
    let old_query = so.candidate_query.clone();
    let old_char_len = old_query.chars().count();
    // Append fast path: keep only offsets whose next byte folds to
    // the appended ASCII character.
    if !old_query.is_empty()
        && !so.candidates_legacy
        && query.is_ascii()
        && is_literal_query(&query)
        && query.starts_with(&old_query)
        && query[old_query.len()..].chars().count() == 1
    {
        let snapshot =
            (so.candidate_offsets.len() <= SNAPSHOT_LIMIT).then(|| so.candidate_offsets.clone());
        let added = query.as_bytes()[old_query.len()];
        let filtered: Vec<u32> = {
            let text = so
                .incremental_search_options
                .as_ref()
                .map_or("", |iso| iso.screen.orig_text.as_str());
            so.candidate_offsets
                .iter()
                .copied()
                .filter(|&offset| {
                    let start = offset as usize;
                    match text.as_bytes().get(start) {
                        Some(b) if b.is_ascii() => text
                            .as_bytes()
                            .get(start + old_query.len())
                            .is_some_and(|b| b.eq_ignore_ascii_case(&added)),
                        // Matches starting on a multi-byte char can
                        // fold to several ASCII bytes (e.g. Kelvin
                        // sign for "k"): compare char by char.
                        Some(_) => text[start..]
                            .chars()
                            .zip(query.chars())
                            .all(|(a, b)| a.to_lowercase().eq(b.to_lowercase())),
                        None => false,
                    }
                })
                .collect()
        };
        if let Some(snapshot) = snapshot {
            so.candidate_snapshots.insert(old_char_len, snapshot);
        }
        so.candidate_snapshots.retain(|len, _| *len <= old_char_len);
        so.candidate_offsets = filtered;
        so.candidate_query = query;
        return;
    }
    // Backspace: restore the snapshot for the shortened query.
    if !old_query.is_empty()
        && old_query.starts_with(&query)
        && old_query[query.len()..].chars().count() == 1
        && let Some(snapshot) = so.candidate_snapshots.remove(&query.chars().count())
    {
        so.candidate_offsets = snapshot;
        let kept_len = query.chars().count();
        so.candidate_snapshots.retain(|len, _| *len <= kept_len);
        so.candidate_query = query;
        return;
    }
    // Any other edit: one contiguous rescan.
    let scanned = {
        let text = so
            .incremental_search_options
            .as_ref()
            .map_or("", |iso| iso.screen.orig_text.as_str());
        scan_candidate_offsets(text, &query)
    };
    so.candidate_snapshots.clear();
    if let Some(offsets) = scanned {
        so.candidate_offsets = offsets;
        so.candidates_legacy = false;
    } else {
        so.candidate_offsets.clear();
        so.candidates_legacy = true;
    }
    so.candidate_query = query;
}

/// Candidate byte offsets plus the line index, for preview jumps.
pub(super) struct CandidateIndex<'a> {
    pub offsets: &'a [u32],
    pub line_offsets: &'a [u32],
}

#[allow(clippy::too_many_arguments)]
pub(super) fn preview_line<'a>(
    iso: &IncrementalSearchOpts<'a>,
    query: &Regex,
    line_idx: usize,
    line: &'a str,
    visible_lines: &mut Vec<Cow<'a, str>>,
    upper_mark: &mut Option<usize>,
    wrapped: bool,
    include_pre_match: bool,
) {
    if upper_mark.is_none()
        && !include_pre_match
        && !query.is_match(&ANSI_REGEX.replace_all(line, ""))
    {
        return;
    }

    let row_start = *iso.lines_to_row_map.get(line_idx).unwrap_or(&0);
    let mut match_row_idx = None;
    let formatted_rows = screen::format_line(
        line,
        iso.line_number_digits(),
        screen::display_number_for(iso.display_numbers, line_idx),
        iso.line_numbers,
        iso.cols,
        iso.screen.line_wrapping,
    );

    let formatted_rows = screen::rows_with_search_ranges(formatted_rows, Some(query))
        .enumerate()
        .map(|(i, (sfr, ranges))| {
            let absolute_row = row_start + i;
            if ranges.is_empty() {
                (
                    iso.screen.formatted_lines.get(absolute_row).map_or_else(
                        || Cow::Owned(sfr.to_string()),
                        |s| Cow::Borrowed(s.as_str()),
                    ),
                    ranges,
                    absolute_row,
                )
            } else {
                if wrapped || absolute_row >= iso.initial_upper_mark {
                    match_row_idx = Some(absolute_row);
                }
                (Cow::Owned(sfr.to_string()), ranges, absolute_row)
            }
        })
        .collect::<Vec<_>>();

    let mut formatted_rows = formatted_rows
        .into_iter()
        .map(|(row, ranges, _absolute_row)| {
            if ranges.is_empty() {
                return row;
            }
            let current_range = None;
            if iso.output_styling {
                Cow::Owned(highlight_search_matches(
                    &row,
                    query,
                    current_range,
                    iso.content_start_chars(),
                    iso.color_depth,
                    iso.highlight_styles,
                ))
            } else {
                row
            }
        })
        .collect::<Vec<_>>();

    if upper_mark.is_none() && !include_pre_match {
        let Some(match_row_idx) = match_row_idx else {
            return;
        };
        let skip_rows = match_row_idx.saturating_sub(row_start);
        *upper_mark = Some(match_row_idx);
        visible_lines.extend(formatted_rows.drain(skip_rows..));
    } else {
        if upper_mark.is_none() {
            *upper_mark = match_row_idx;
        }
        visible_lines.append(&mut formatted_rows);
    }

    if visible_lines.len() >= iso.writable_rows {
        visible_lines.truncate(iso.writable_rows);
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn incremental_preview<'a>(
    iso: &IncrementalSearchOpts<'a>,
    query: &'a Regex,
    index: Option<&CandidateIndex>,
) -> Option<IncrementalPreview<'a>> {
    if iso.writable_rows == 0 {
        return None;
    }

    let top_line_idx = iso.lines_to_row_map.row_to_line(iso.initial_upper_mark)?;
    let text = iso.screen.orig_text.as_str();
    let owned_line_offsets = if index.is_some() {
        Vec::new()
    } else {
        compute_line_offsets(text).0
    };
    let line_offsets: &[u32] = index.map_or(&owned_line_offsets, |index| index.line_offsets);
    let line_start = |line_idx: usize| -> usize {
        line_offsets
            .get(line_idx)
            .map_or(text.len(), |&offset| offset as usize)
    };

    let mut visible_lines: Vec<Cow<str>> = Vec::with_capacity(iso.writable_rows);
    let mut upper_mark = None;
    let mut next_line_idx = top_line_idx;

    for (local_idx, line) in text[line_start(top_line_idx)..].lines().enumerate() {
        let line_idx = top_line_idx + local_idx;
        next_line_idx = line_idx + 1;
        preview_line(
            iso,
            query,
            line_idx,
            line,
            &mut visible_lines,
            &mut upper_mark,
            false,
            true,
        );
        if visible_lines.len() >= iso.writable_rows {
            break;
        }
    }
    if upper_mark.is_some() {
        return Some(IncrementalPreview {
            rows: visible_lines,
            upper_mark: iso.initial_upper_mark,
        });
    }

    // Pass 2: no match on this page. Discard the preserved page and
    // jump to the first match below, aligned to the top as before.
    // With candidates, start at that match's line directly instead
    // of scanning every line up to it.
    visible_lines.clear();
    upper_mark = None;
    let mut viewport_upper_mark = None;

    let pass2_start = index.map_or(Some(next_line_idx), |index| {
        index
            .offsets
            .iter()
            .find(|&&offset| offset as usize >= line_start(next_line_idx))
            .map(|&offset| offset_line(line_offsets, offset))
    });
    if let Some(pass2_start) = pass2_start {
        for (local_idx, line) in text[line_start(pass2_start)..].lines().enumerate() {
            let line_idx = pass2_start + local_idx;
            preview_line(
                iso,
                query,
                line_idx,
                line,
                &mut visible_lines,
                &mut upper_mark,
                false,
                false,
            );
            if visible_lines.len() >= iso.writable_rows {
                break;
            }
        }
    }

    // Backfill near-EOF matches so the preview still occupies a full viewport.
    if let Some(um) = upper_mark
        && visible_lines.len() < iso.writable_rows
    {
        let start = iso
            .screen
            .formatted_lines_count()
            .saturating_sub(iso.writable_rows);
        let to_insert = um.saturating_sub(start);
        let shift = visible_lines.len();

        visible_lines.extend(
            iso.screen
                .formatted_lines
                .iter()
                .skip(start)
                .take(to_insert)
                .map(Into::into),
        );
        visible_lines.rotate_left(shift);
        viewport_upper_mark = Some(start);
    }

    if upper_mark.is_none() {
        // Wrap-around: with candidates, start at the last match above
        // the preserved page; without, scan from the top as before.
        let pass3_start = index.map_or(Some(0), |index| {
            let top_byte = u32::try_from(line_start(top_line_idx)).unwrap_or(u32::MAX);
            let before = index.offsets.partition_point(|&offset| offset < top_byte);
            (before > 0).then(|| offset_line(line_offsets, index.offsets[before - 1]))
        });
        if let Some(pass3_start) = pass3_start {
            for (local_idx, line) in text[line_start(pass3_start)..].lines().enumerate() {
                let line_idx = pass3_start + local_idx;
                if line_idx >= top_line_idx {
                    break;
                }
                preview_line(
                    iso,
                    query,
                    line_idx,
                    line,
                    &mut visible_lines,
                    &mut upper_mark,
                    true,
                    false,
                );
                if visible_lines.len() >= iso.writable_rows {
                    break;
                }
            }
        }
    }

    Some(IncrementalPreview {
        rows: visible_lines,
        upper_mark: viewport_upper_mark.or(upper_mark)?,
    })
}

pub(super) fn run_incremental_search<'a, F, O>(
    out: &mut O,
    so: &'a SearchOpts<'a>,
    incremental_search_condition: F,
) -> crate::Result<Option<usize>>
where
    O: Write,
    F: Fn(&'a SearchOpts) -> bool,
{
    let Some(iso) = so.incremental_search_options.as_ref() else {
        return Ok(None);
    };
    let screen = iso.screen;
    let line_numbers = iso.line_numbers;
    let initial_upper_mark = iso.initial_upper_mark;
    let initial_left_mark = iso.initial_left_mark;

    // Failed or disabled previews restore the exact pre-search viewport.
    let reset_screen = |out: &mut O, so: &SearchOpts<'_>| -> crate::Result {
        display::write_text_checked(
            out,
            &screen.formatted_lines,
            initial_upper_mark,
            so.rows.into(),
            so.cols.into(),
            screen.line_wrapping,
            initial_left_mark,
            line_numbers,
            screen.line_count(),
            iso.color_depth,
        )?;
        Ok(())
    };

    let query = match so.compiled_regex.as_ref() {
        Some(query) if incremental_search_condition(so) => query,
        _ => {
            reset_screen(out, so)?;
            return Ok(None);
        }
    };

    let index = (!so.candidates_legacy)
        .then(|| CandidateIndex {
            offsets: &so.candidate_offsets,
            line_offsets: so.line_offsets.as_deref().unwrap_or(&[]),
        })
        .filter(|index| !index.line_offsets.is_empty());
    // No candidates anywhere: the preview would be discarded anyway.
    if index.as_ref().is_some_and(|index| index.offsets.is_empty()) {
        reset_screen(out, so)?;
        return Ok(None);
    }

    let Some(preview) = incremental_preview(iso, query, index.as_ref()) else {
        reset_screen(out, so)?;
        return Ok(None);
    };

    display::write_text_checked(
        out,
        &preview.rows,
        0,
        so.rows.into(),
        so.cols.into(),
        iso.screen.line_wrapping,
        iso.initial_left_mark,
        iso.line_numbers,
        iso.screen.line_count(),
        iso.color_depth,
    )?;

    Ok(Some(preview.upper_mark))
}
