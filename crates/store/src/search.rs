use rusqlite::{params, Connection, Row};

use crate::error::StoreError;
use crate::model::{role_from_str, SearchHit, SearchMethod};

/// Minimum number of code points for the FTS5 `trigram` path. The trigram
/// tokenizer indexes 3-character sequences, so shorter terms (including common
/// 1-2 character Chinese words) cannot match and fall back to `LIKE`.
pub const TRIGRAM_MIN: usize = 3;

/// SQL string literal wrapping for a trigram substring search.
///
/// FTS5 treats a double-quoted string as a literal phrase; embedded double
/// quotes are escaped by doubling them, so arbitrary user text (quotes, `*`,
/// `(`, `:`) is matched verbatim instead of being parsed as query syntax.
#[must_use]
pub fn fts_match_phrase(query: &str) -> String {
    let mut out = String::with_capacity(query.len() + 2);
    out.push('"');
    for ch in query.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Escape `query` for use inside a `LIKE ... ESCAPE '\'` pattern.
#[must_use]
pub fn like_escape(query: &str) -> String {
    let mut out = String::with_capacity(query.len() + 2);
    for ch in query.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

#[must_use]
pub fn choose_method(query: &str) -> SearchMethod {
    if query.chars().count() >= TRIGRAM_MIN {
        SearchMethod::Fts
    } else {
        SearchMethod::Like
    }
}

const FTS_SQL: &str = "SELECT m.id, s.session_id, m.seq, m.role, substr(m.search_text, 1, 300)
   FROM messages_fts f
   JOIN messages m ON m.id = f.rowid
   JOIN sessions s ON s.id = m.session_row
  WHERE messages_fts MATCH ?1
    AND (?2 IS NULL OR s.session_id = ?2)
  ORDER BY s.updated_at DESC, m.session_row, m.seq
  LIMIT ?3";

const LIKE_SQL: &str = "SELECT m.id, s.session_id, m.seq, m.role, substr(m.search_text, 1, 300)
   FROM messages m
   JOIN sessions s ON s.id = m.session_row
  WHERE m.search_text LIKE ?1 ESCAPE '\\'
    AND (?2 IS NULL OR s.session_id = ?2)
  ORDER BY s.updated_at DESC, m.session_row, m.seq
  LIMIT ?3";

/// Project `(session_id, seq, role, snippet)` from a result row. A named fn so
/// both query arms share one `MappedRows` closure type.
fn map_row(row: &Row<'_>) -> rusqlite::Result<(String, i64, String, Option<String>)> {
    Ok((row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
}

/// Search every stored message for `query`.
///
/// Dispatches to the FTS5 trigram index for queries of `TRIGRAM_MIN` or more
/// code points and to a `LIKE` substring scan otherwise, so short Chinese terms
/// still match. `session_id` optionally scopes the search. Results are ordered
/// by session recency then message order, capped at `limit`.
pub fn search(
    conn: &Connection,
    query: &str,
    session_id: Option<&str>,
    limit: i64,
) -> Result<Vec<SearchHit>, StoreError> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let method = choose_method(query);

    // Bind either a quoted FTS phrase (>= TRIGRAM_MIN code points) or an
    // escaped LIKE pattern; the two paths differ only in SQL and bound term.
    let (sql, term): (&str, String) = match method {
        SearchMethod::Fts => (FTS_SQL, fts_match_phrase(query)),
        SearchMethod::Like => (LIKE_SQL, format!("%{}%", like_escape(query))),
    };

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![term, session_id, limit], map_row)?;

    let mut hits = Vec::new();
    for row in rows {
        let (session_id, seq, role_raw, snippet) = row?;
        hits.push(SearchHit {
            session_id,
            seq,
            role: role_from_str(&role_raw)?,
            snippet: snippet.unwrap_or_default(),
            method,
        });
    }
    Ok(hits)
}

/// One candidate for the §33 P1 memory adjudication flow: a similar existing
/// memory entry the caller should merge into (`UPDATE`) instead of duplicating.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryCandidate {
    /// Index into the caller's `entries` slice (rowid of the temp table).
    pub index: usize,
    /// FTS5 `rank` (bm25, lower is better); 0.0 on the LIKE fallback path.
    pub rank: f64,
}

/// Rank the caller's in-memory memory entries by similarity to `query` —
/// the mem0 vector top-s replacement, built on FTS5 `trigram` so CJK and
/// partial-word matches work without any embedding model. The query's words
/// (trigram-length or longer) are OR'd together, so an entry sharing any
/// keyword is a candidate; bm25 ranks the survivors.
///
/// The entries are the caller's freshly parsed MEMORY.md bullets, so the
/// markdown file stays the single source of truth and the transient index can
/// never go stale (manual `/remember` or external edits are always seen).
/// An infallible `Vec`: any internal failure degrades to "no candidates",
/// which only loses a hint, never a write.
#[must_use]
pub fn memory_candidates(entries: &[String], query: &str, top_k: usize) -> Vec<MemoryCandidate> {
    let query = query.trim();
    if entries.is_empty() || query.is_empty() || top_k == 0 {
        return Vec::new();
    }
    // Short queries (common 1-2 char Chinese words) cannot trigram-match;
    // a plain case-insensitive substring scan keeps them useful.
    if query.chars().count() < TRIGRAM_MIN {
        let needle = query.to_lowercase();
        return entries
            .iter()
            .enumerate()
            .filter(|(_, text)| text.to_lowercase().contains(&needle))
            .take(top_k)
            .map(|(index, _)| MemoryCandidate { index, rank: 0.0 })
            .collect();
    }
    let Ok(conn) = Connection::open_in_memory() else {
        return Vec::new();
    };
    if conn
        .execute(
            "CREATE VIRTUAL TABLE candidates USING fts5(text, tokenize='trigram');",
            [],
        )
        .is_err()
    {
        return Vec::new();
    }
    {
        let Ok(mut stmt) = conn.prepare("INSERT INTO candidates(rowid, text) VALUES (?1, ?2);")
        else {
            return Vec::new();
        };
        for (index, text) in entries.iter().enumerate() {
            if stmt.execute(params![index as i64, text]).is_err() {
                return Vec::new();
            }
        }
    }
    // A whole-sentence trigram phrase demands a contiguous substring, which
    // recalls nothing; OR-ing the query's words recalls entries sharing any
    // keyword (mem0 top-s intent). Tokens under the trigram minimum cannot
    // match and are dropped.
    let query_sql = query
        .split_whitespace()
        .filter(|token| token.chars().count() >= TRIGRAM_MIN)
        .map(fts_match_phrase)
        .collect::<Vec<_>>()
        .join(" OR ");
    if query_sql.is_empty() {
        let needle = query.to_lowercase();
        return entries
            .iter()
            .enumerate()
            .filter(|(_, text)| text.to_lowercase().contains(&needle))
            .take(top_k)
            .map(|(index, _)| MemoryCandidate { index, rank: 0.0 })
            .collect();
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT rowid, rank FROM candidates WHERE candidates MATCH ?1 ORDER BY rank LIMIT ?2;",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map(params![query_sql, top_k as i64], |row| {
        Ok(MemoryCandidate {
            index: usize::try_from(row.get::<_, i64>(0).unwrap_or_default()).unwrap_or_default(),
            rank: row.get(1).unwrap_or_default(),
        })
    });
    rows.map_or_else(
        |_| Vec::new(),
        |mapped| mapped.collect::<Result<Vec<_>, _>>().unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        choose_method, fts_match_phrase, like_escape, memory_candidates, MemoryCandidate,
        SearchMethod, TRIGRAM_MIN,
    };

    #[test]
    fn candidates_rank_similar_entries_first() {
        let entries: Vec<String> = [
            "prefer uv over pip for python deps",
            "rust toolchain follows latest stable",
            "python deps pinned in requirements.txt",
            "uses cargo make as build tool",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let hits = memory_candidates(&entries, "python dependencies", 2);
        assert_eq!(hits.len(), 2, "top_k caps the list");
        assert_ne!(hits[0].index, hits[1].index);
        // bm25 rank: lower is better.
        assert!(hits[0].rank <= hits[1].rank);
    }

    #[test]
    fn short_queries_fall_back_to_substring_scan() {
        let entries: Vec<String> = vec![
            "用 uv 管理 Python 依赖".to_string(),
            "cargo make 构建".to_string(),
        ];
        let hits = memory_candidates(&entries, "依赖", 3);
        assert_eq!(
            hits,
            vec![MemoryCandidate {
                index: 0,
                rank: 0.0
            }],
            "2 code points < trigram min => LIKE-style scan"
        );
    }

    #[test]
    fn empty_inputs_yield_no_candidates() {
        let one = vec!["x".to_string()];
        assert!(memory_candidates(&[], "query", 3).is_empty());
        assert!(memory_candidates(&one, "  ", 3).is_empty());
        assert!(memory_candidates(&one, "query", 0).is_empty());
    }

    #[test]
    fn dispatches_by_code_point_length() {
        assert_eq!(choose_method("笔记"), SearchMethod::Like, "2 chars => LIKE");
        assert_eq!(choose_method("笔记本"), SearchMethod::Fts, "3 chars => FTS");
        assert_eq!(TRIGRAM_MIN, 3);
    }

    #[test]
    fn fts_phrase_wraps_and_doubles_quotes() {
        assert_eq!(fts_match_phrase("abc"), "\"abc\"");
        assert_eq!(fts_match_phrase("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn like_escape_backslashes_wildcards() {
        assert_eq!(like_escape("100%"), "100\\%");
        assert_eq!(like_escape("a_b\\c"), "a\\_b\\\\c");
        assert_eq!(like_escape("plain"), "plain");
    }
}
