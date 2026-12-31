use crate::types::TextItem;

/// Options for searching text items.
pub struct SearchOptions {
    pub phrase: String,
    pub case_sensitive: bool,
}

/// Search text items for phrase matches, returning synthetic merged items.
///
/// Consecutive text items are concatenated and searched. When a phrase spans
/// multiple items, the result is a single merged item with a combined bounding
/// box and the matched text. Font metadata is taken from the first matched item.
pub fn search_items(items: &[TextItem], options: &SearchOptions) -> Vec<TextItem> {
    let mut results = Vec::new();
    // An empty phrase matches nothing. Without this guard, `str::contains("")`
    // is always true, so every item would emit a spurious empty-text match.
    if options.phrase.is_empty() {
        return results;
    }
    let normalize = |s: &str| -> String {
        if options.case_sensitive {
            s.to_string()
        } else {
            // Lowercasing a capital sigma gives "ς" or "σ" depending on the letters around it,
            // which differ between the phrase and an item holding part of the word.
            s.to_lowercase().replace('ς', "σ")
        }
    };
    let q = normalize(&options.phrase);

    // Join all items into one text, keeping the range each item takes in it.
    let mut text = String::new();
    let mut ranges = Vec::with_capacity(items.len());
    for (i, cur) in items.iter().enumerate() {
        if i > 0 {
            // If two items are on the same line and spatially adjacent, join without a space.
            let prev = &items[i - 1];
            let font_size = prev.font_size.or(cur.font_size).unwrap_or(12.0);
            let same_line = (cur.y - prev.y).abs() < font_size * 0.5;
            let gap = cur.x - (prev.x + prev.width);
            if !(same_line && gap <= font_size * 0.3) {
                text.push(' ');
            }
        }
        let start = text.len();
        text.push_str(&normalize(&cur.text));
        ranges.push(start..text.len());
    }

    let mut matches: Vec<(usize, usize)> = Vec::new();
    let mut previous_end = 0;
    let mut from = 0;
    while let Some(offset) = text[from..].find(&q) {
        let start = from + offset;
        let end = start + q.len();
        from = start + q.chars().next().map_or(1, char::len_utf8);

        let first = ranges.partition_point(|r| r.end <= start);
        let last = ranges.partition_point(|r| r.start < end) - 1;
        // A blank phrase can match the space between two items, which is in neither.
        if first > last {
            continue;
        }
        if start < previous_end {
            // Matches of a phrase like "0 0" can overlap; keep the one in fewer items.
            if let Some(previous) = matches.last_mut()
                && last - first < previous.1 - previous.0
            {
                *previous = (first, last);
                previous_end = end;
            }
            continue;
        }
        previous_end = end;
        // A phrase repeated within the same items has the same box, so return it once.
        if matches.last() != Some(&(first, last)) {
            matches.push((first, last));
        }
    }

    for (first, last) in matches {
        // Merge bounding boxes of matched items
        let matched = &items[first..=last];
        let x = matched.iter().map(|m| m.x).fold(f32::INFINITY, f32::min);
        let y = matched.iter().map(|m| m.y).fold(f32::INFINITY, f32::min);
        let x2 = matched
            .iter()
            .map(|m| m.x + m.width)
            .fold(f32::NEG_INFINITY, f32::max);
        let y2 = matched
            .iter()
            .map(|m| m.y + m.height)
            .fold(f32::NEG_INFINITY, f32::max);

        results.push(TextItem {
            text: options.phrase.clone(),
            x,
            y,
            width: x2 - x,
            height: y2 - y,
            font_name: matched[0].font_name.clone(),
            font_size: matched[0].font_size,
            ..Default::default()
        });
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(text: &str, x: f32, y: f32, width: f32) -> TextItem {
        TextItem {
            text: text.into(),
            x,
            y,
            width,
            height: 12.0,
            font_name: Some("Arial".into()),
            font_size: Some(12.0),
            ..Default::default()
        }
    }

    #[test]
    fn single_item_match() {
        let items = vec![make_item("hello world", 0.0, 0.0, 80.0)];
        let opts = SearchOptions {
            phrase: "hello world".into(),
            case_sensitive: false,
        };
        let results = search_items(&items, &opts);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text, "hello world");
    }

    #[test]
    fn multi_item_phrase() {
        // Three items on the same line with gaps large enough to insert spaces
        let items = vec![
            make_item("0°C", 0.0, 0.0, 20.0),
            make_item("to", 30.0, 0.0, 12.0),
            make_item("70°C", 52.0, 0.0, 24.0),
        ];
        let opts = SearchOptions {
            phrase: "0°C to 70°C".into(),
            case_sensitive: false,
        };
        let results = search_items(&items, &opts);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text, "0°C to 70°C");
        assert_eq!(results[0].x, 0.0);
        assert_eq!(results[0].width, 76.0); // 52 + 24
    }

    #[test]
    fn case_insensitive() {
        let items = vec![make_item("Hello World", 0.0, 0.0, 80.0)];
        let opts = SearchOptions {
            phrase: "hello world".into(),
            case_sensitive: false,
        };
        assert_eq!(search_items(&items, &opts).len(), 1);
    }

    #[test]
    fn case_sensitive_no_match() {
        let items = vec![make_item("Hello World", 0.0, 0.0, 80.0)];
        let opts = SearchOptions {
            phrase: "hello world".into(),
            case_sensitive: true,
        };
        assert_eq!(search_items(&items, &opts).len(), 0);
    }

    #[test]
    fn no_match() {
        let items = vec![make_item("foo bar", 0.0, 0.0, 40.0)];
        let opts = SearchOptions {
            phrase: "baz".into(),
            case_sensitive: false,
        };
        assert_eq!(search_items(&items, &opts).len(), 0);
    }

    #[test]
    fn empty_phrase_matches_nothing() {
        let items = vec![
            make_item("alpha", 0.0, 0.0, 30.0),
            make_item("beta", 0.0, 20.0, 30.0),
            make_item("gamma", 0.0, 40.0, 30.0),
        ];
        let opts = SearchOptions {
            phrase: String::new(),
            case_sensitive: false,
        };
        assert_eq!(search_items(&items, &opts).len(), 0);
    }

    #[test]
    fn multiple_matches() {
        let items = vec![
            make_item("hello", 0.0, 0.0, 30.0),
            make_item("world", 0.0, 20.0, 30.0),
            make_item("hello", 0.0, 40.0, 30.0),
        ];
        let opts = SearchOptions {
            phrase: "hello".into(),
            case_sensitive: false,
        };
        let results = search_items(&items, &opts);
        assert_eq!(results.len(), 2);
    }

    fn search(items: &[TextItem], phrase: &str) -> Vec<TextItem> {
        let opts = SearchOptions {
            phrase: phrase.into(),
            case_sensitive: false,
        };
        search_items(items, &opts)
    }

    #[test]
    fn phrase_wrapped_onto_the_next_line() {
        let items = vec![
            make_item(
                "ods obtain identities by associating Detection",
                50.0,
                0.0,
                236.0,
            ),
            make_item(
                "Boxes whose scores are higher than a threshold",
                50.0,
                12.0,
                230.0,
            ),
            make_item("The objects with low", 50.0, 24.0, 100.0),
        ];
        let results = search(&items, "detection boxes");
        assert_eq!(results.len(), 1);
        assert_eq!((results[0].x, results[0].width), (50.0, 236.0));
        assert_eq!((results[0].y, results[0].height), (0.0, 24.0));
    }

    #[test]
    fn line_that_ends_one_match_and_starts_the_next() {
        let items = vec![
            make_item("a long line that ends with detection", 0.0, 0.0, 200.0),
            make_item("boxes, and one more line with detection", 0.0, 20.0, 200.0),
            make_item("boxes at the start of the last line", 0.0, 40.0, 200.0),
        ];
        let results = search(&items, "detection boxes");
        let tops: Vec<f32> = results.iter().map(|r| r.y).collect();
        assert_eq!(tops, [0.0, 20.0]);
    }

    #[test]
    fn repeats_within_one_item_are_one_match() {
        let items = vec![make_item("box by box", 0.0, 0.0, 60.0)];
        assert_eq!(search(&items, "box").len(), 1);
    }

    #[test]
    fn overlapping_matches_keep_the_one_in_fewer_items() {
        let items = vec![
            make_item("Rev 0", 0.0, 0.0, 30.0),
            make_item("0 0", 0.0, 20.0, 18.0),
        ];
        let results = search(&items, "0 0");
        assert_eq!(results.len(), 1);
        assert_eq!((results[0].y, results[0].height), (20.0, 12.0));
    }

    #[test]
    fn blank_phrase_matches_no_gap_between_items() {
        let items = vec![
            make_item("alpha", 0.0, 0.0, 30.0),
            make_item("beta", 0.0, 20.0, 30.0),
        ];
        assert_eq!(search(&items, " ").len(), 0);
    }

    #[test]
    fn case_insensitive_final_sigma_split_from_its_word() {
        // The two items touch, so they are joined without a space
        let items = vec![
            make_item("ΟΔΟ", 0.0, 0.0, 24.0),
            make_item("Σ", 24.0, 0.0, 8.0),
        ];
        assert_eq!(search(&items, "οδος").len(), 1);
    }

    #[test]
    fn lowercase_that_changes_length_keeps_the_box() {
        let items = vec![
            make_item("İİİİ", 0.0, 0.0, 30.0),
            make_item("total", 0.0, 20.0, 30.0),
        ];
        let results = search(&items, "TOTAL");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].y, 20.0);
    }
}
