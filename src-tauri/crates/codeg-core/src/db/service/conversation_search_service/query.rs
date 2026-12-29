//! What a search finds: the messages with every word of it, and the titles.
//!
//! The full-text index is of runs of three characters without their positions,
//! which keeps it small: it says which messages may have a word, and `LIKE`
//! says which do. Words too short for it are looked for in all the text. Only
//! ASCII letters are the same in either case, as `LIKE` has it.

use std::cmp::Reverse;
use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, FromQueryResult, QueryFilter, Value};

use super::{doc, in_scope, millis, sql, status, Filter, FoundMessage};
use crate::db::entities::conversation::ConversationKind;
use crate::db::error::DbError;
use crate::db::service::conversation_makers::Makers;
use crate::db::service::conversation_service;
use crate::db::AppDatabase;
use crate::models::conversation_search::{
    ConversationSearchHit, ConversationSearchMatch, ConversationSearchQuery,
    ConversationSearchResults, SearchRole, MARK_CLOSE, MARK_OPEN,
};
use crate::models::DbConversationSummary;

/// The characters of a query that count.
const QUERY_MAX: usize = 200;
/// The conversations a search gives, at most.
const HITS_MAX: u32 = 50;
/// About how many characters an excerpt has.
const EXCERPT: usize = 160;

// ── the words ───────────────────────────────────────────────────────────────

/// The words of a query, each to be found: split at white space, `"…"` whole.
pub fn terms(query: &str) -> Vec<String> {
    let query: String = query
        .trim()
        .chars()
        .take(QUERY_MAX)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut terms: Vec<String> = Vec::new();
    let mut rest = query.trim_start();
    while !rest.is_empty() {
        let (term, after) = match rest.strip_prefix('"') {
            // Not closed, it goes to the end: it is still being typed.
            Some(phrase) => phrase.split_once('"').unwrap_or((phrase, "")),
            None => rest.split_once(char::is_whitespace).unwrap_or((rest, "")),
        };
        rest = after.trim_start();
        if !term.trim().is_empty() && !terms.iter().any(|known| known.eq_ignore_ascii_case(term)) {
            terms.push(term.to_owned());
        }
    }
    terms
}

/// Whether messages are looked through for `terms`. A single character is a
/// word in Chinese, Japanese or Korean; any other is in nearly every message.
fn in_messages(terms: &[String]) -> bool {
    let mut chars = terms.iter().flat_map(|term| term.chars());
    match (chars.next(), chars.next()) {
        (Some(only), None) => is_cjk(only),
        (first, _) => first.is_some(),
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{1100}'..='\u{11ff}'
        | '\u{3005}'..='\u{3007}'
        | '\u{3040}'..='\u{30ff}'
        | '\u{3130}'..='\u{318f}'
        | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff66}'..='\u{ff9f}'
        | '\u{20000}'..='\u{3ffff}'
    )
}

/// The index's query for what may have `terms`: every run of three characters
/// in them (it can't be asked for longer ones). `None` when all are shorter.
fn runs(terms: &[String]) -> Option<String> {
    let mut runs: Vec<String> = Vec::new();
    for term in terms {
        let chars: Vec<char> = term.chars().collect();
        for run in chars.windows(3) {
            let run: String = run.iter().collect();
            let run = format!("\"{}\"", run.replace('"', "\"\""));
            if !runs.contains(&run) {
                runs.push(run);
            }
        }
    }
    (!runs.is_empty()).then(|| runs.join(" AND "))
}

/// ` AND <column> LIKE …` for each of `terms`.
fn has_all(column: &str, terms: &[String], values: &mut Vec<Value>) -> String {
    let mut condition = String::new();
    for term in terms {
        let mut pattern = String::from("%");
        for c in term.chars() {
            if matches!(c, '%' | '_' | '\\') {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        pattern.push('%');
        values.push(pattern.into());
        condition.push_str(&format!(" AND {column} LIKE ? ESCAPE '\\'"));
    }
    condition
}

// ── what is looked through ──────────────────────────────────────────────────

/// The conversations a search may come up with, as a condition on
/// `conversation c`. The one place that says so. (Their folder, their state and
/// what they are named are read as they are now, never kept with the text.)
fn visible(filter: &Filter, values: &mut Vec<Value>) -> String {
    let mut condition = format!(
        "{} AND EXISTS (SELECT 1 FROM folder f \
         WHERE f.id = c.folder_id AND f.deleted_at IS NULL) \
         AND (c.kind <> 'ask' OR EXISTS (SELECT 1 FROM conversation p \
         WHERE p.id = c.parent_id AND p.deleted_at IS NULL))",
        in_scope()
    );
    let folders = filter.folder_ids.iter().flatten();
    any_of("c.folder_id", folders.copied(), &mut condition, values);
    let agents = filter.agent_types.iter().flatten();
    any_of("c.agent_type", agents.cloned(), &mut condition, values);
    condition
}

/// Limit `condition` to where `column` is one of `these`; none are all.
fn any_of<T: Into<Value>>(
    column: &str,
    these: impl Iterator<Item = T>,
    condition: &mut String,
    values: &mut Vec<Value>,
) {
    let before = values.len();
    values.extend(these.map(Into::into));
    let marks = vec!["?"; values.len() - before];
    if !marks.is_empty() {
        condition.push_str(&format!(" AND {column} IN ({})", marks.join(", ")));
    }
}

/// `FROM … WHERE …` for the messages with all of `terms`, `d` being the
/// message and `c` its conversation. `None` when none are looked through.
///
/// `CROSS JOIN` keeps the order: the index asked once, not once a message.
fn messages_with(terms: &[String], filter: &Filter, values: &mut Vec<Value>) -> Option<String> {
    if !in_messages(terms) {
        return None;
    }
    let mut from = match runs(terms) {
        Some(runs) => {
            values.push(runs.into());
            String::from(
                "FROM conversation_search_fts CROSS JOIN conversation_search_doc d \
                 ON d.id = conversation_search_fts.rowid \
                 CROSS JOIN conversation c ON c.id = d.conversation_id \
                 WHERE conversation_search_fts MATCH ? AND ",
            )
        }
        None => String::from(
            "FROM conversation_search_doc d \
             CROSS JOIN conversation c ON c.id = d.conversation_id WHERE ",
        ),
    };
    from.push_str(&visible(filter, values));
    if let Some(since) = filter.since {
        from.push_str(" AND d.at >= ?");
        values.push(since.timestamp_millis().into());
    }
    from.push_str(&has_all("d.body", terms, values));
    Some(from)
}

/// Whose words a row of `role` is, in a conversation Codeg started or not.
fn role_of(role: &str, by_codeg: bool) -> SearchRole {
    match (role, by_codeg) {
        ("user", false) => SearchRole::Owner,
        ("user", true) => SearchRole::Prompt,
        _ => SearchRole::Agent,
    }
}

async fn makers(conn: &DatabaseConnection) -> Makers {
    Makers::load(&AppDatabase { conn: conn.clone() }).await
}

/// The messages with every one of `terms`, newest first, at most `max`.
pub async fn candidates(
    conn: &DatabaseConnection,
    filter: &Filter,
    terms: &[String],
    max: u64,
) -> Result<Vec<FoundMessage>, DbError> {
    #[derive(FromQueryResult)]
    struct Row {
        id: i64,
        conversation_id: i32,
        item_id: String,
        role: String,
        body: String,
        at: i64,
        kind: ConversationKind,
        title: Option<String>,
        folder_id: i32,
        agent_type: String,
    }
    let mut values = Vec::new();
    let Some(from) = messages_with(terms, filter, &mut values) else {
        return Ok(Vec::new());
    };
    values.push((max as i64).into());
    let query = format!(
        "SELECT d.id, d.conversation_id, d.item_id, d.role, d.body, d.at, \
         c.kind, c.title, c.folder_id, c.agent_type {from} ORDER BY d.at DESC, d.id DESC LIMIT ?"
    );
    let rows = Row::find_by_statement(sql(query, values)).all(conn).await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let makers = makers(conn).await;
    Ok(rows
        .into_iter()
        .map(|row| {
            let made = makers.of(row.conversation_id, &row.kind);
            FoundMessage {
                id: row.id,
                conversation_id: row.conversation_id,
                item_id: row.item_id,
                role: role_of(&row.role, made.by_codeg),
                by_codeg: made.by_codeg,
                bot: made.bot,
                title: row.title,
                folder_id: row.folder_id,
                agent_type: row.agent_type,
                body: row.body,
                at: millis(row.at),
            }
        })
        .collect())
}

// ── the search ──────────────────────────────────────────────────────────────

/// A conversation as it is ranked.
#[derive(Default)]
struct Ranked {
    /// When it last changed, if its title has the words.
    titled: Option<i64>,
    /// Its best message: whose, when, which.
    best: Option<(SearchRole, Reverse<i64>, i64)>,
    matches: u32,
}

impl Ranked {
    /// Titles first, then by whose words they are; the newest first in each.
    fn rank(&self) -> (bool, Option<SearchRole>, Reverse<i64>) {
        match (self.titled, self.best) {
            (Some(at), _) => (false, None, Reverse(at)),
            (None, best) => (
                true,
                best.map(|(role, ..)| role),
                best.map_or(Reverse(0), |(_, at, _)| at),
            ),
        }
    }
}

/// The conversations whose title has all the words, or a message of theirs.
pub async fn search(
    conn: &DatabaseConnection,
    query: &ConversationSearchQuery,
) -> Result<ConversationSearchResults, DbError> {
    let status = status(conn).await?;
    let terms = terms(&query.query);
    if terms.is_empty() {
        return Ok(ConversationSearchResults {
            status,
            ..Default::default()
        });
    }
    let filter = Filter {
        folder_ids: query.folder_ids.clone(),
        agent_types: query
            .agent_types
            .as_ref()
            .map(|agents| agents.iter().map(|a| a.as_wire().into_owned()).collect()),
        since: None,
    };
    let mut ranked: Vec<(i32, Ranked)> = rank(conn, &terms, &filter).await?.into_iter().collect();
    ranked.sort_by_key(|(id, found)| (found.rank(), Reverse(*id)));
    let limit = query.limit.unwrap_or(HITS_MAX).clamp(1, HITS_MAX) as usize;
    let more = ranked.len() > limit;
    ranked.truncate(limit);
    Ok(ConversationSearchResults {
        hits: hits(conn, ranked, &terms).await?,
        more,
        status,
    })
}

/// Every conversation that has all of `terms`, with its best message. The text
/// stays in the database: a common word is in most of it.
async fn rank(
    conn: &DatabaseConnection,
    terms: &[String],
    filter: &Filter,
) -> Result<HashMap<i32, Ranked>, DbError> {
    #[derive(FromQueryResult)]
    struct Titled {
        id: i32,
        updated_at: DateTime<Utc>,
    }
    /// One side of a conversation. `id` is the message of `at`: SQLite takes
    /// it from the row the only `MAX` is of.
    #[derive(FromQueryResult)]
    struct Side {
        conversation_id: i32,
        kind: ConversationKind,
        role: String,
        matches: i64,
        at: i64,
        id: i64,
    }
    let mut ranked: HashMap<i32, Ranked> = HashMap::new();

    let mut values = Vec::new();
    let query = format!(
        "SELECT c.id, c.updated_at FROM conversation c WHERE {}{}",
        visible(filter, &mut values),
        has_all("c.title", terms, &mut values)
    );
    for row in Titled::find_by_statement(sql(query, values))
        .all(conn)
        .await?
    {
        ranked.entry(row.id).or_default().titled = Some(row.updated_at.timestamp_millis());
    }

    let mut values = Vec::new();
    let Some(from) = messages_with(terms, filter, &mut values) else {
        return Ok(ranked);
    };
    let query = format!(
        "SELECT d.conversation_id, c.kind, d.role, COUNT(*) AS matches, MAX(d.at) AS at, d.id \
         {from} GROUP BY d.conversation_id, d.role"
    );
    let sides = Side::find_by_statement(sql(query, values))
        .all(conn)
        .await?;
    if sides.is_empty() {
        return Ok(ranked);
    }
    let makers = makers(conn).await;
    for side in sides {
        let made = makers.of(side.conversation_id, &side.kind);
        let this = (
            role_of(&side.role, made.by_codeg),
            Reverse(side.at),
            side.id,
        );
        let found = ranked.entry(side.conversation_id).or_default();
        found.matches += side.matches as u32;
        if found.best.is_none_or(|best| this < best) {
            found.best = Some(this);
        }
    }
    Ok(ranked)
}

/// `ranked` as they are listed. One that went meanwhile is left out.
async fn hits(
    conn: &DatabaseConnection,
    ranked: Vec<(i32, Ranked)>,
    terms: &[String],
) -> Result<Vec<ConversationSearchHit>, DbError> {
    let ids: Vec<i32> = ranked.iter().map(|(id, _)| *id).collect();
    let mut summaries = conversation_service::list_by_ids(conn, &ids).await?;
    conversation_service::fill_summary_extras(conn, &mut summaries).await?;
    let mut summaries: HashMap<i32, DbConversationSummary> = summaries
        .into_iter()
        .map(|summary| (summary.id, summary))
        .collect();
    let best = ranked
        .iter()
        .filter_map(|(_, found)| found.best.map(|(_, _, id)| id));
    let mut messages: HashMap<i64, doc::Model> = doc::Entity::find()
        .filter(doc::Column::Id.is_in(best))
        .all(conn)
        .await?
        .into_iter()
        .map(|row| (row.id, row))
        .collect();
    Ok(ranked
        .into_iter()
        .filter_map(|(id, found)| {
            let conversation = summaries.remove(&id)?;
            let best = found.best.and_then(|(role, _, id)| {
                let message = messages.remove(&id)?;
                Some(ConversationSearchMatch {
                    match_id: id,
                    role,
                    excerpt: excerpt(&message.body, terms),
                    at: millis(message.at),
                })
            });
            let title_matched = found.titled.is_some();
            (title_matched || best.is_some()).then_some(ConversationSearchHit {
                conversation,
                title_matched,
                best,
                matches: found.matches,
            })
        })
        .collect())
}

// ── the excerpt ─────────────────────────────────────────────────────────────

/// Where a word is in a text, in characters.
struct Place {
    from: usize,
    to: usize,
    term: usize,
}

/// The part of `body` that has the most of `terms`, on one line, each between
/// [`MARK_OPEN`] and [`MARK_CLOSE`]; `…` where it was cut.
pub fn excerpt(body: &str, terms: &[String]) -> String {
    let text = on_one_line(body);
    let lower = in_lower_case(&text);
    let mut places: Vec<Place> = Vec::new();
    for (n, term) in terms.iter().enumerate() {
        let term = in_lower_case(&on_one_line(term));
        if term.is_empty() {
            continue;
        }
        for (from, window) in lower.windows(term.len()).enumerate() {
            if window == term {
                places.push(Place {
                    from,
                    to: from + term.len(),
                    term: n,
                });
            }
        }
    }
    places.sort_by_key(|place| place.from);

    // As much around it on either side; near an end, more on the other.
    let (first, last) = most_words(&places, terms.len());
    let length = EXCERPT.max(last - first);
    let mut from = first.saturating_sub((length - (last - first)) / 2);
    let mut to = (from + length).min(text.len());
    from = from.min(to.saturating_sub(length));
    while from > 0 && from < first && (text[from] == ' ' || goes_on(&text, from)) {
        from += 1;
    }
    while to < text.len() && to > last && (text[to - 1] == ' ' || goes_on(&text, to)) {
        to -= 1;
    }

    let mut marked = vec![false; to - from];
    for place in &places {
        for at in place.from.max(from)..place.to.min(to) {
            marked[at - from] = true;
        }
    }
    let mut out = String::new();
    if from > 0 {
        out.push('…');
    }
    let mut open = false;
    for (c, marked) in text[from..to].iter().zip(marked) {
        if marked != open {
            out.push(if marked { MARK_OPEN } else { MARK_CLOSE });
            open = marked;
        }
        out.push(*c);
    }
    if open {
        out.push(MARK_CLOSE);
    }
    if to < text.len() {
        out.push('…');
    }
    out
}

/// The first stretch no longer than about an excerpt that has the most of the
/// words: from the first of them to the end of the last.
fn most_words(places: &[Place], terms: usize) -> (usize, usize) {
    let mut best = (0, 0);
    let mut most = 0;
    for (n, first) in places.iter().enumerate() {
        let mut seen = vec![false; terms];
        let mut words = 0;
        let mut to = first.to;
        for place in places[n..]
            .iter()
            .take_while(|place| place.from < first.from + EXCERPT)
        {
            if !std::mem::replace(&mut seen[place.term], true) {
                words += 1;
                to = to.max(place.to);
            }
        }
        if words > most {
            most = words;
            best = (first.from, to);
        }
        if most == terms {
            break;
        }
    }
    best
}

/// `text` with each run of white space as one space, and without the marks:
/// one of its own would be taken for a match.
fn on_one_line(text: &str) -> Vec<char> {
    let mut line: Vec<char> = Vec::with_capacity(text.len());
    for c in text.trim().chars() {
        if c.is_whitespace() {
            if line.last().is_some_and(|last| *last != ' ') {
                line.push(' ');
            }
        } else if c != MARK_OPEN && c != MARK_CLOSE {
            line.push(c);
        }
    }
    line
}

/// ASCII only, so every character stays where it is.
fn in_lower_case(text: &[char]) -> Vec<char> {
    text.iter().map(char::to_ascii_lowercase).collect()
}

/// Whether what is seen as one character goes on at `at`: with an accent, an
/// emoji's colour, the rest of a family or of a flag.
fn goes_on(text: &[char], at: usize) -> bool {
    let adds = matches!(
        text[at],
        '\u{200d}'
        | '\u{300}'..='\u{36f}'
        | '\u{20d0}'..='\u{20ff}'
        | '\u{fe00}'..='\u{fe0f}'
        | '\u{1f3fb}'..='\u{1f3ff}'
        | '\u{e0020}'..='\u{e007f}'
    );
    // A flag is two letters of its own kind, and the next flag follows it.
    let of_flag = |c: &char| ('\u{1f1e6}'..='\u{1f1ff}').contains(c);
    let half_a_flag = || {
        let before = text[..at].iter().rev().take_while(|c| of_flag(c)).count();
        of_flag(&text[at]) && before % 2 == 1
    };
    adds || text[at - 1] == '\u{200d}' || half_a_flag()
}
