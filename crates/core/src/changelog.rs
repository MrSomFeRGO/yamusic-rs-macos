//! История изменений приложения.

#[derive(Debug, PartialEq, Eq)]
pub struct ReleaseNotes {
    pub version: String,
    pub date: String,
    pub groups: Vec<Group>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Group {
    pub title: String,
    pub items: Vec<String>,
}

/// Версии и их изменения в порядке, заданном в CHANGELOG.md.
pub fn parse(text: &str) -> Vec<ReleaseNotes> {
    let mut releases = Vec::<ReleaseNotes>::new();
    let mut in_release = false;
    let mut in_item = false;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(heading) = raw.strip_prefix("## ") {
            in_release = false;
            if let Some((version, date)) = heading.strip_prefix('[').and_then(|h| h.split_once(']'))
                .filter(|(version, _)| !version.is_empty() && *version != "Unreleased")
            {
                let date = date.trim().trim_start_matches('—').trim();
                releases.push(ReleaseNotes { version: version.into(), date: date.into(), groups: Vec::new() });
                in_release = true;
            }
            in_item = false;
        } else if in_release {
            let groups = &mut releases.last_mut().unwrap().groups;
            if let Some(title) = raw.strip_prefix("### ") {
                groups.push(Group { title: title.trim().into(), items: Vec::new() });
                in_item = false;
            } else if let Some(group) = groups.last_mut() {
                if let Some(item) = line.strip_prefix("- ") {
                    group.items.push(item.trim().into());
                    in_item = true;
                } else if line.is_empty() {
                    in_item = false;
                } else if let Some(item) = group.items.last_mut().filter(|_| in_item || raw.starts_with([' ', '\t']))
                {
                    item.push(' ');
                    item.push_str(line);
                }
            }
        }
    }
    releases
}

/// Заметки из тела релиза GitHub без инструкции по установке.
pub fn extract_release_notes(body: &str) -> String {
    body.split_once("<!-- yamusic:changelog:start -->")
        .and_then(|(_, rest)| rest.split_once("<!-- yamusic:changelog:end -->"))
        .map_or_else(String::new, |(notes, _)| notes.trim().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_groups() {
        let notes = parse(concat!(
            "# История изменений\n",
            "## [Unreleased]\n### Добавлено\n- В работе\n",
            "## [1.2.1-4] — 2026-12-18\n### Добавлено\n- История изменений\n### Исправлено\n- Автозапуск\n",
            "## [1.2.1-3] — 2026-12-17\n### Исправлено\n- Перемотка\n",
            "## Справка\n### Примечание\n- Не относится к релизу\n",
        ));
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].version, "1.2.1-4");
        assert_eq!(notes[0].date, "2026-12-18");
        assert_eq!(notes[0].groups.len(), 2);
        assert_eq!(notes[0].groups[0], Group { title: "Добавлено".into(), items: vec!["История изменений".into()] });
        assert_eq!(notes[0].groups[1].items, ["Автозапуск"]);
        assert_eq!(notes[1].version, "1.2.1-3");
        assert_eq!(notes[1].date, "2026-12-17");
        assert_eq!(notes[1].groups.len(), 1);
        assert_eq!(notes[1].groups[0].items, ["Перемотка"]);
        assert!(parse("").is_empty());
    }

    #[test]
    fn multiline_items() {
        let notes = parse("## [1.2.1-4]\r\n### Добавлено\r\n- Первая\r\n  строка пункта\r\nи продолжение\r\n- Второй пункт\r\n\r\nОтдельный абзац\r\n");
        assert_eq!(notes[0].groups[0].items, ["Первая строка пункта и продолжение", "Второй пункт"]);
    }

    #[test]
    fn markers() {
        let start = "<!-- yamusic:changelog:start -->";
        let end = "<!-- yamusic:changelog:end -->";
        let section = "## [1.2.1-4]\n\n### Добавлено\n\n- История изменений";
        assert_eq!(extract_release_notes(&format!("До\n{start}\r\n{section}\r\n{end}\nПосле")), section);
        for body in ["## macOS", start, end, &format!("{end}\n{start}"), &format!("{start}\n{end}")] {
            assert!(extract_release_notes(body).is_empty(), "{body}");
        }
    }
}
