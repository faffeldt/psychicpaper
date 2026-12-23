//! Turns the bytes of a feed into articles.

use anyhow::{Context, Result};
use feed_rs::{
    model::{Entry, Link, Text},
    parser,
};
use scraper::{Html, Node};
use url::Url;

use crate::db::NewArticle;

const MAX_AGE: i64 = 14 * 24 * 60 * 60;
const TEASER_LENGTH: usize = 300;
const INLINE_TAGS: &[&str] = &[
    "a", "abbr", "b", "cite", "code", "del", "em", "font", "i", "ins", "kbd", "mark", "q", "s", "small", "span",
    "strong", "sub", "sup", "time", "u", "wbr",
];

/// `address` is where the feed was found after all redirects.
pub fn parse(feed: &[u8], address: &Url, now: i64) -> Result<Vec<NewArticle>> {
    let feed = parser::Builder::new()
        // By default a missing ID is made from link and title, so an edited title would become a second article.
        .id_generator(|_, _, _| String::new())
        .build()
        .parse(feed)
        .context("not a valid feed")?;
    Ok(feed
        .entries
        .into_iter()
        .filter_map(|entry| article(entry, address, now))
        .collect())
}

fn article(entry: Entry, address: &Url, now: i64) -> Option<NewArticle> {
    let published_at = entry
        .published
        .or(entry.updated)
        .map_or(now, |date| date.timestamp().as_second().min(now));
    if published_at < now - MAX_AGE {
        return None;
    }
    let url = article_link(&entry.links, address)?;
    let id = entry.id.trim();
    Some(NewArticle {
        external_id: if id.is_empty() { url.clone() } else { id.into() },
        title: title(&entry.title?)?,
        teaser: entry.summary.and_then(|summary| teaser(&summary)),
        published_at,
        url,
    })
}

fn article_link(links: &[Link], address: &Url) -> Option<String> {
    links
        .iter()
        // These lead back to the feed itself, whose address can contain a secret.
        .filter(|link| !link.href.is_empty() && !link.href.starts_with('#'))
        .filter_map(|link| {
            let url = address.join(&link.href).ok()?;
            let is_article = link.target.is_none() && matches!(link.rel.as_deref(), None | Some("alternate"));
            matches!(url.scheme(), "http" | "https").then_some((is_article, url))
        })
        .min_by_key(|(is_article, _)| !is_article)
        .map(|(_, url)| url.into())
}

fn title(text: &Text) -> Option<String> {
    // feed-rs unescapes Atom's HTML titles twice, so a mentioned <dialog> looks like a tag. Real markup gets closed.
    let is_html = is_html(text) && text.content.contains("</");
    Some(plain_text(&text.content, is_html)).filter(|title| !title.is_empty())
}

fn teaser(text: &Text) -> Option<String> {
    let teaser = plain_text(&text.content, is_html(text));
    // Hacker News sends nothing but a link with this text.
    if teaser.is_empty() || teaser == "Comments" {
        return None;
    }
    let mut cuts = teaser.char_indices().map(|(at, _)| at).skip(TEASER_LENGTH - 1);
    let (Some(last), Some(limit)) = (cuts.next(), cuts.next()) else {
        return Some(teaser);
    };
    let end = teaser[..limit].rfind(' ').unwrap_or(last);
    Some(format!("{}…", &teaser[..end]))
}

fn is_html(text: &Text) -> bool {
    text.content_type.as_str() != "text/plain"
}

fn plain_text(content: &str, is_html: bool) -> String {
    let html = if is_html {
        Html::parse_fragment(content)
    } else {
        Html::parse_fragment(&content.replace('<', "&lt;"))
    };
    let is_block = |node: &Node| {
        node.as_element()
            .is_some_and(|element| !INLINE_TAGS.contains(&element.name()))
    };

    let mut text = String::new();
    for node in html.tree.root().descendants() {
        if is_block(node.value()) || node.prev_sibling().is_some_and(|previous| is_block(previous.value())) {
            text.push(' ');
        }
        if let Some(part) = node.value().as_text() {
            text.push_str(part);
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 24 * 60 * 60;

    fn parse_all(feed: &str) -> Vec<NewArticle> {
        let address = Url::parse("https://example.com/blog/feed.xml?token=secret").unwrap();
        parse(feed.as_bytes(), &address, NOW).unwrap()
    }

    fn rss(items: &str) -> Vec<NewArticle> {
        parse_all(&format!(r#"<rss version="2.0"><channel>{items}</channel></rss>"#))
    }

    fn atom(entries: &str) -> Vec<NewArticle> {
        parse_all(&format!(
            r#"<feed xmlns="http://www.w3.org/2005/Atom">{entries}</feed>"#
        ))
    }

    fn rss_teaser(description: &str) -> Option<String> {
        let item = format!("<item><title>T</title><link>/a</link><description>{description}</description></item>");
        rss(&item).remove(0).teaser
    }

    #[test]
    fn the_id_is_the_feeds_own_or_the_link_but_never_depends_on_the_title() {
        let articles = rss(
            "<item><guid> 42 </guid><title>With ID</title><link>https://a.test/1</link></item>
             <item><title>Before</title><link>https://a.test/2</link></item>
             <item><title>After</title><link>https://a.test/2</link></item>",
        );
        let ids: Vec<_> = articles.iter().map(|article| article.external_id.as_str()).collect();
        assert_eq!(ids, ["42", "https://a.test/2", "https://a.test/2"]);
    }

    #[test]
    fn links_are_resolved_and_must_lead_to_a_web_page() {
        let articles = atom(
            r##"<entry><title>Relative</title><link href="../post"/></entry>
            <entry><title>Second link</title><link rel="self" href="/self"/><link rel="alternate" href="/page"/></entry>
            <entry><title>Only link</title><link rel="related" href="/related"/></entry>
            <entry><title>Script</title><link href="javascript:alert(1)"/></entry>
            <entry><title>File</title><link href="file:///etc/passwd"/></entry>
            <entry><title>The feed itself</title><link href=""/><link href="#1"/></entry>
            <entry><title>No link</title></entry>
            <entry><link href="/no-title"/></entry>"##,
        );
        let urls: Vec<_> = articles.iter().map(|article| article.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://example.com/post",
                "https://example.com/page",
                "https://example.com/related"
            ]
        );
    }

    #[test]
    fn dates_are_never_in_the_future_and_old_articles_are_skipped() {
        let entry = |title: &str, tag: &str, at: i64| {
            let at = jiff::Timestamp::from_second(at).unwrap();
            format!("<entry><title>{title}</title><link href='/{title}'/><{tag}>{at}</{tag}></entry>")
        };
        let articles = atom(
            &[
                entry("future", "published", NOW + DAY),
                entry("updated", "updated", NOW - DAY),
                entry("limit", "published", NOW - 14 * DAY),
                entry("old", "published", NOW - 14 * DAY - 1),
                "<entry><title>undated</title><link href='/undated'/></entry>".into(),
            ]
            .concat(),
        );
        let dates: Vec<_> = articles
            .iter()
            .map(|article| (article.title.as_str(), article.published_at))
            .collect();
        assert_eq!(
            dates,
            [
                ("future", NOW),
                ("updated", NOW - DAY),
                ("limit", NOW - 14 * DAY),
                ("undated", NOW)
            ]
        );
    }

    #[test]
    fn titles_lose_markup_but_keep_mentioned_tags() {
        let link = r#"<link href="/a"/>"#;
        for (title, expected) in [
            ("<title>Why I use &lt;dialog&gt;</title>", "Why I use <dialog>"),
            (
                r#"<title type="html">Why I use &amp;lt;dialog&amp;gt;</title>"#,
                "Why I use <dialog>",
            ),
            (
                r#"<title type="html">&lt;b&gt;R&amp;amp;D&lt;/b&gt;s  &amp;#8220;big&amp;#8221; day</title>"#,
                "R&Ds “big” day",
            ),
        ] {
            assert_eq!(atom(&format!("<entry>{title}{link}</entry>"))[0].title, expected);
        }

        let articles = rss("<item><link>/a</link><title>Why I use &lt;dialog&gt;</title></item>
             <item><link>/b</link><title><![CDATA[Q&amp;A:\n &#8220;why?&#8221;]]></title></item>");
        assert_eq!(articles[0].title, "Why I use <dialog>");
        assert_eq!(articles[1].title, "Q&A: “why?”");
    }

    #[test]
    fn teasers_are_plain_text() {
        for (description, expected) in [
            (
                "<![CDATA[<p>One</p><p>Two<br>three</p>four]]>",
                Some("One Two three four"),
            ),
            (
                "<![CDATA[<b>Open</b>AI&nbsp;&amp; <a href='/x'>co</a>.]]>",
                Some("OpenAI & co."),
            ),
            ("<![CDATA[<img src='/pixel.gif'> ]]>", None),
            (
                "<![CDATA[<a href='https://news.ycombinator.com/item?id=1'>Comments</a>]]>",
                None,
            ),
        ] {
            assert_eq!(rss_teaser(description).as_deref(), expected, "{description}");
        }

        let golem = atom(
            r#"<entry><title type="html">T</title><link rel="alternate" href="/a"/>
            <summary type="html">Eine Prüfung. (&lt;a href=&quot;/ki/&quot;&gt;KI&lt;/a&gt;, &lt;a href=&quot;/x/&quot;&gt;X&lt;/a&gt;)
            &lt;img src=&quot;https://cpx.golem.de/cpx.php?class=17&amp;amp;aid=1&quot; alt=&quot;&quot; /&gt;</summary></entry>"#,
        );
        assert_eq!(golem[0].teaser.as_deref(), Some("Eine Prüfung. (KI, X)"));
    }

    #[test]
    fn long_teasers_end_at_a_word() {
        let exact = format!("{} end", "ü".repeat(296));
        assert_eq!(rss_teaser(&exact), Some(exact));
        assert_eq!(
            rss_teaser(&format!("{} word", "ü".repeat(296))),
            Some(format!("{}…", "ü".repeat(296)))
        );
        assert_eq!(rss_teaser(&"ü".repeat(301)), Some(format!("{}…", "ü".repeat(299))));
    }

    #[test]
    fn a_web_page_is_not_a_feed() {
        let address = Url::parse("https://example.com/").unwrap();
        let error = parse(b"<!DOCTYPE html><html><body>Hi</body></html>", &address, NOW).unwrap_err();
        assert_eq!(error.to_string(), "not a valid feed");
    }
}
