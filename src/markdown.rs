use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};

pub struct Paragraph<'a> {
    pub headings: Vec<String>,
    pub excerpt: &'a str,
    pub start_line: usize,
    pub end_line: usize,
}

pub struct WikiLink<'a> {
    pub raw: &'a str,
    pub target: String,
    pub line: usize,
}

#[derive(Default)]
pub struct ParsedNote<'a> {
    pub paragraphs: Vec<Paragraph<'a>>,
    pub links: Vec<WikiLink<'a>>,
}

pub fn parse(markdown: &str) -> ParsedNote<'_> {
    let body_start = body_offset(markdown);
    let body = &markdown[body_start..];
    let mut line_starts = vec![0];
    line_starts.extend(markdown.match_indices('\n').map(|(offset, _)| offset + 1));
    let line_at = |offset| line_starts.partition_point(|&start| start <= body_start + offset);

    let mut note = ParsedNote::default();
    let mut headings = Vec::<(u8, String)>::new();
    let mut heading = String::new();
    let mut heading_level = None;
    let mut paragraph_start = None;
    let options = Options::ENABLE_WIKILINKS
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH;

    for (event, range) in Parser::new_ext(body, options).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                heading_level = Some(level as u8);
                heading.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                let level = heading_level.take().expect("heading start");
                while headings.last().is_some_and(|(prior, _)| *prior >= level) {
                    headings.pop();
                }
                headings.push((level, heading.trim().to_owned()));
            }
            Event::Text(text) | Event::Code(text) if heading_level.is_some() => {
                heading.push_str(&text);
            }
            Event::SoftBreak | Event::HardBreak if heading_level.is_some() => heading.push(' '),
            Event::Start(Tag::Paragraph) => paragraph_start = Some(range.start),
            Event::End(TagEnd::Paragraph) => {
                let start = paragraph_start.take().expect("paragraph start");
                let content = &body[start..range.end];
                let excerpt = content.trim();
                if !excerpt.is_empty() {
                    let start_line = line_at(start + content.len() - content.trim_start().len());
                    let end_line = line_at(start + content.trim_end().len() - 1);
                    note.paragraphs.push(Paragraph {
                        headings: headings.iter().map(|(_, title)| title.clone()).collect(),
                        excerpt,
                        start_line,
                        end_line,
                    });
                }
            }
            Event::Start(
                Tag::Link {
                    link_type: LinkType::WikiLink { .. },
                    dest_url,
                    ..
                }
                | Tag::Image {
                    link_type: LinkType::WikiLink { .. },
                    dest_url,
                    ..
                },
            ) => note.links.push(WikiLink {
                raw: &body[range.clone()],
                target: dest_url.into_string(),
                line: line_at(range.start),
            }),
            _ => {}
        }
    }
    note
}

pub(crate) fn body_offset(markdown: &str) -> usize {
    let start = usize::from(markdown.starts_with('\u{feff}')) * '\u{feff}'.len_utf8();
    let mut lines = markdown[start..].split_inclusive('\n');
    let Some(first) = lines.next() else {
        return start;
    };
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return start;
    }

    let mut offset = start + first.len();
    for line in lines {
        offset += line.len();
        if matches!(line.trim_end_matches(['\r', '\n']), "---" | "...") {
            return offset;
        }
    }
    start
}
