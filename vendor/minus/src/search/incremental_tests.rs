#![allow(clippy::trivial_regex)]

use super::{IncrementalSearchOpts, incremental_preview};
use crate::PagerState;

#[test]
fn long_unicode_queries_preserve_text_positions_beyond_terminal_coordinates() {
    use super::*;
    let mut state = PagerState::new().unwrap();
    state.search_state.search_mode = SearchMode::Forward;
    state.search_state.last_search_query = "😀".repeat(65535);
    let mut options = SearchOpts::from(&state);
    assert_eq!(options.cursor_position, 65536);
    assert_eq!(options.word_index.last(), Some(&65535));
    assert_eq!(
        byte_index_at_character_position(&options.string, 65536),
        options.string.len()
    );
    options.ev = Some(Event::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)));
    handle_key_press(&mut Vec::new(), &mut options, |_| false).unwrap();
    assert_eq!(options.cursor_position, 65536);
    assert_eq!(
        options.terminal_cursor_column(),
        options.cols.saturating_sub(1)
    );
}

#[test]
fn unstyled_preview_and_selected_query_keep_search_behavior() {
    let mut state = PagerState::new().unwrap();
    state.output_styling = false;
    state.screen.orig_text = "before\nmatch here\nafter\n".to_string();
    state.search_state.last_search_query = "match".to_string();
    state.search_state.search_mode = super::SearchMode::Forward;
    state.reformat_display().unwrap();
    let options = IncrementalSearchOpts::from(&state);
    let query = regex::Regex::new("match").unwrap();
    let preview = incremental_preview(&options, &query, None).unwrap();
    assert!(preview.rows.iter().any(|row| row.contains("match")));
    assert!(preview.rows.iter().all(|row| !row.contains('\x1b')));
    let search = super::SearchOpts::from(&state);
    assert!(search.query_selected);
    let mut output = Vec::new();
    super::write_search_query(&mut output, &search).unwrap();
    assert_eq!(output, b"match");
}

#[test]
fn preview_highlights_matches_before_confirmation() {
    const FOREGROUND: &str = "\x1b[38;2;130;170;255m";
    const CURRENT_BACKGROUND: &str = "\x1b[48;2;80;103;151m";
    const OTHER_BACKGROUND: &str = "\x1b[48;2;43;53;75m";

    let mut state = PagerState::new().unwrap();
    state.cols = 80;
    state.rows = 5;
    state.screen.orig_text = format!(
        "before\n{FOREGROUND}match here match\x1b[0m\n{FOREGROUND}match again\x1b[0m\nafter\n"
    );
    state.reformat_display().unwrap();
    let options = IncrementalSearchOpts::from(&state);
    let query = regex::Regex::new("match").unwrap();

    let preview = incremental_preview(&options, &query, None).unwrap();
    let matching_rows = preview
        .rows
        .iter()
        .filter(|row| row.contains("match"))
        .collect::<Vec<_>>();

    assert_eq!(matching_rows.len(), 2);
    assert!(matching_rows.iter().all(|row| row.contains(FOREGROUND)));
    assert_eq!(
        matching_rows
            .iter()
            .map(|row| row.matches(CURRENT_BACKGROUND).count())
            .sum::<usize>(),
        0
    );
    assert_eq!(
        matching_rows
            .iter()
            .map(|row| row.matches(OTHER_BACKGROUND).count())
            .sum::<usize>(),
        3
    );

    state.highlight_styles.search = crate::HighlightColors {
        foreground: Some(crate::PromptColor::Black),
        background: Some(crate::PromptColor::Green),
    };
    state.highlight_styles.search_current = crate::HighlightColors {
        foreground: Some(crate::PromptColor::Reset),
        background: Some(crate::PromptColor::Red),
    };
    let options = IncrementalSearchOpts::from(&state);
    let preview = incremental_preview(&options, &query, None).unwrap();
    let custom = preview
        .rows
        .iter()
        .map(std::borrow::Cow::as_ref)
        .collect::<String>();
    assert!(
        custom.contains("\x1b[30;102m")
            && !custom.contains("\x1b[39;101m")
            && !custom.contains("\x1b[1;4m"),
        "{custom:?}"
    );
    state.highlight_styles = crate::HighlightStyles::default();
    state.color_depth = crate::ColorDepth::Ansi16;
    state.search_state.search_mode = super::SearchMode::Forward;
    let mut search = super::SearchOpts::from(&state);
    search.compiled_regex = Some(query);
    for enabled in [true, false] {
        let mut output = Vec::new();
        super::run_incremental_search(&mut output, &search, |_| enabled).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("38;") && !output.contains("48;"));
        if enabled {
            // Typing preview: occurrences use the plain search style
            // (ANSI16 fallback: cyan background), never the current one.
            assert!(output.contains("\x1b[30;106m"), "{output:?}");
            assert!(!output.contains("\x1b[30;103m"), "{output:?}");
        }
    }
}

#[test]
fn preview_reports_backfilled_viewport_position() {
    let mut state = PagerState::new().unwrap();
    state.cols = 80;
    state.rows = 4;
    state.screen.orig_text = "zero\none\ntwo\nthree\nfour\nfive\ntarget\n".to_string();
    state.reformat_display().unwrap();
    let options = IncrementalSearchOpts::from(&state);
    let query = regex::Regex::new("target").unwrap();

    let preview = incremental_preview(&options, &query, None).unwrap();

    assert_eq!(
        preview.upper_mark,
        state
            .screen
            .formatted_lines_count()
            .saturating_sub(state.content_rows())
    );
    assert!(preview.rows.last().unwrap().contains("target"));
}

#[test]
fn preview_preserves_current_page_context() {
    let mut state = PagerState::new().unwrap();
    state.cols = 80;
    state.rows = 5;
    state.screen.orig_text = (0..10)
        .map(|i| {
            if i == 7 {
                "line7 target".to_string()
            } else {
                format!("line{i}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    state.reformat_display().unwrap();
    state.upper_mark = 5;
    let options = IncrementalSearchOpts::from(&state);
    let query = regex::Regex::new("target").unwrap();

    let preview = incremental_preview(&options, &query, None).unwrap();

    assert_eq!(preview.upper_mark, 5);
    assert_eq!(preview.rows.len(), 4);
    assert!(preview.rows[0].contains("line5"), "{}", preview.rows[0]);
    assert!(
        preview.rows[2].contains("line7") && preview.rows[2].contains("target"),
        "{}",
        preview.rows[2]
    );
    assert!(preview.rows[3].contains("line8"), "{}", preview.rows[3]);
    assert!(!preview.rows.iter().any(|row| row.contains("line9")));
}

#[test]
fn preview_gutter_uses_display_numbers() {
    let mut state = PagerState::new().unwrap();
    state.cols = 80;
    state.rows = 5;
    state.line_numbers = crate::LineNumbers::Enabled;
    state.screen.orig_text = "a\nb\nc\n".to_string();
    state.line_navigation = Some(crate::LineNavigation::from_current(vec![
        Some(1),
        Some(2),
        Some(3),
    ]));
    state.display_numbers = Some(std::sync::Arc::from(
        vec![Some(1), None, Some(1)].into_boxed_slice(),
    ));
    state.reformat_display().unwrap();
    let options = IncrementalSearchOpts::from(&state);
    let query = regex::Regex::new("c").unwrap();

    let preview = incremental_preview(&options, &query, None).unwrap();

    assert!(preview.rows[0].contains("1. a"), "{}", preview.rows[0]);
    assert_eq!(preview.rows[1].trim(), "b");
    assert!(
        preview.rows[2].starts_with("1. ") && preview.rows[2].contains('c'),
        "{}",
        preview.rows[2]
    );
}

#[test]
fn confirmed_current_match_uses_plain_search_colors() {
    use crate::search::SearchRange;

    let styles = crate::HighlightStyles {
        search: crate::HighlightColors {
            foreground: Some(crate::PromptColor::Black),
            background: Some(crate::PromptColor::White),
        },
        search_current: crate::HighlightColors {
            foreground: Some(crate::PromptColor::Black),
            background: Some(crate::PromptColor::White),
        },
        ..Default::default()
    };
    let query = regex::Regex::new("match").unwrap();
    let plain = crate::search::highlight_search_matches(
        "xx match yy",
        &query,
        None,
        0,
        crate::ColorDepth::Ansi16,
        styles,
    );
    let current = crate::search::highlight_search_matches(
        "xx match yy",
        &query,
        Some(SearchRange { start: 3, end: 8 }),
        0,
        crate::ColorDepth::Ansi16,
        styles,
    );
    assert!(!plain.contains("\x1b[1;4m"), "{plain:?}");
    assert!(!current.contains("\x1b[1;4m"), "{current:?}");
    assert_eq!(plain, current);
    assert!(current.contains("match"), "{current:?}");
}

#[test]
fn preview_gutter_width_matches_normal_rows_when_numbers_restart() {
    let mut state = PagerState::new().unwrap();
    state.cols = 80;
    state.rows = 20;
    state.line_numbers = crate::LineNumbers::Enabled;
    let lines: Vec<String> = (0..12)
        .map(|i| {
            if i == 11 {
                "needle".to_string()
            } else {
                format!("l{i}")
            }
        })
        .collect();
    state.screen.orig_text = lines.join("\n") + "\n";
    let map: Vec<Option<usize>> = (0..12).map(|i| Some(i % 2 + 1)).collect();
    state.line_navigation = Some(crate::LineNavigation::from_current(map.clone()));
    state.display_numbers = Some(std::sync::Arc::from(map.into_boxed_slice()));
    state.reformat_display().unwrap();
    let options = IncrementalSearchOpts::from(&state);
    let query = regex::Regex::new("needle").unwrap();

    let preview = incremental_preview(&options, &query, None).unwrap();

    let matched = &preview.rows[11];
    assert!(
        crate::selection::strip_ansi(matched).starts_with("2. needle"),
        "{matched:?}"
    );
    assert_eq!(
        crate::selection::strip_ansi(matched).as_ref(),
        state.screen.formatted_lines[11].as_str()
    );
}

fn brute_offsets(text: &str, query: &str) -> Vec<u32> {
    let insensitive = !query.chars().any(|c| c.is_uppercase());
    let regex = regex::bytes::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(insensitive)
        .build()
        .unwrap();
    regex
        .find_iter(text.as_bytes())
        .map(|m| u32::try_from(m.start()).unwrap())
        .collect()
}

#[test]
fn candidates_narrow_on_append_and_restore_on_backspace() {
    use super::*;
    let mut state = PagerState::new().unwrap();
    state.cols = 80;
    state.rows = 10;
    state.search_state.search_mode = SearchMode::Forward;
    state.screen.orig_text = "Far far away\nFARTHER\nnope\nfar\n".to_string();
    state.reformat_display().unwrap();
    let text = state.screen.orig_text.clone();
    let mut so = SearchOpts::from(&state);
    let set_query = |so: &mut SearchOpts, query: &str| {
        so.string = query.to_string();
        so.compiled_regex = compile_query(query);
        update_candidates(so);
    };

    set_query(&mut so, "f");
    assert_eq!(so.candidate_offsets, brute_offsets(&text, "f"));
    set_query(&mut so, "fa");
    assert_eq!(so.candidate_offsets, brute_offsets(&text, "fa"));
    set_query(&mut so, "far");
    assert_eq!(so.candidate_offsets, brute_offsets(&text, "far"));
    // Backspace restores the snapshot for the shorter query.
    set_query(&mut so, "fa");
    assert_eq!(so.candidate_offsets, brute_offsets(&text, "fa"));
    // An unrelated edit rescans.
    set_query(&mut so, "fr");
    assert_eq!(so.candidate_offsets, brute_offsets(&text, "fr"));
    // Uppercase in the query makes the scan case-sensitive.
    set_query(&mut so, "FAR");
    assert_eq!(so.candidate_offsets, brute_offsets(&text, "FAR"));
    assert!(!so.candidates_legacy);
}

#[test]
fn preview_jumps_to_first_candidate_below_page() {
    use super::*;
    let mut state = PagerState::new().unwrap();
    state.cols = 80;
    state.rows = 5;
    state.search_state.search_mode = SearchMode::Forward;
    state.screen.orig_text = (0..30)
        .map(|i| {
            if i == 25 {
                "line25 needle".to_string()
            } else {
                format!("line{i}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    state.reformat_display().unwrap();

    let mut so = SearchOpts::from(&state);
    so.string = "needle".to_string();
    so.compiled_regex = compile_query("needle");
    update_candidates(&mut so);
    let mut output = Vec::new();
    let upper = run_incremental_search(&mut output, &so, |_| true).unwrap();
    assert_eq!(upper, Some(25));
    assert!(String::from_utf8(output).unwrap().contains("needle"));

    // No candidates: preview is skipped and the screen resets.
    so.string = "absent".to_string();
    so.compiled_regex = compile_query("absent");
    update_candidates(&mut so);
    let mut output = Vec::new();
    let upper = run_incremental_search(&mut output, &so, |_| true).unwrap();
    assert_eq!(upper, None);
    assert!(String::from_utf8(output).unwrap().contains("line0"));
}

#[test]
fn default_condition_has_no_line_count_limit() {
    use super::*;
    let mut state = PagerState::new().unwrap();
    state.search_state.search_mode = SearchMode::Forward;
    state.screen.orig_text = "a\nb\n".to_string();
    state.reformat_display().unwrap();
    state.screen.line_count = 5001;
    let mut so = SearchOpts::from(&state);
    so.string = "ab".to_string();
    assert!((state.search_state.incremental_search_condition)(&so));
    so.string = "a".to_string();
    assert!(!((state.search_state.incremental_search_condition)(&so)));
}
