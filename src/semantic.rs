use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet};

use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::model::{DIMENSIONS, Model, model_id};
use crate::vault::Vault;

const BATCH_SIZE: usize = 8;
const RANK_CONSTANT: f64 = 60.0;

pub const SCHEMA: &str = "
    CREATE TABLE embeddings (
        key BLOB PRIMARY KEY,
        vector BLOB NOT NULL
    ) WITHOUT ROWID;
    ALTER TABLE vault ADD COLUMN embedding_model TEXT;
    ALTER TABLE passages ADD COLUMN embedding_key BLOB REFERENCES embeddings(key);
    CREATE INDEX passage_embeddings ON passages(embedding_key);
";

const ENABLE_HINT: &str = "run index --embeddings to build the semantic index";

#[derive(Default)]
pub struct Stats {
    pub generated: usize,
    pub reused: usize,
}

pub fn refresh(
    db: &Connection,
    vault: &Vault,
    requested: bool,
    passages_changed: bool,
) -> Result<Option<Stats>> {
    let previous: Option<String> =
        db.query_row("SELECT embedding_model FROM vault", [], |row| row.get(0))?;
    if previous.is_none() && !requested {
        return Ok(None);
    }
    let model_id = model_id();
    let model_changed = previous.as_deref() != Some(model_id.as_str());
    if model_changed {
        db.execute(
            "UPDATE passages SET embedding_key = NULL WHERE embedding_key IS NOT NULL",
            [],
        )?;
        db.execute("UPDATE vault SET embedding_model = ?", [&model_id])?;
    }

    let mut stats = Stats::default();
    let mut model = None;
    let mut missing = db.prepare(
        "SELECT id, path, headings, excerpt FROM passages
         WHERE embedding_key IS NULL ORDER BY id LIMIT ?",
    )?;
    let mut lookup = db.prepare("SELECT 1 FROM embeddings WHERE key = ?")?;
    let mut insert = db.prepare("INSERT INTO embeddings (key, vector) VALUES (?, ?)")?;
    let mut assign = db.prepare("UPDATE passages SET embedding_key = ? WHERE id = ?")?;

    loop {
        let mut rows = missing.query([BATCH_SIZE as u32])?;
        let mut assignments = Vec::new();
        let mut pending = HashSet::new();
        let mut keys = Vec::new();
        let mut inputs = Vec::new();

        while let Some(row) = rows.next()? {
            let path: String = row.get(1)?;
            let headings: String = row.get(2)?;
            let excerpt: String = row.get(3)?;
            let title = path.rsplit('/').next().unwrap_or(&path);
            let title = title.rsplit_once('.').map_or(title, |(stem, _)| stem);
            let headings: Vec<String> = serde_json::from_str(&headings)?;
            let input = format!("{title}\n{}\n\n{excerpt}", headings.join(" > "));

            let mut hasher = Sha256::new();
            hasher.update(model_id.as_bytes());
            hasher.update([0]);
            hasher.update(input.as_bytes());
            let key: [u8; 32] = hasher.finalize().into();
            assignments.push((row.get::<_, i64>(0)?, key));
            if !pending.contains(&key) && !lookup.exists([key.as_slice()])? {
                pending.insert(key);
                keys.push(key);
                inputs.push(input);
            }
        }
        drop(rows);

        if assignments.is_empty() {
            break;
        }
        if !inputs.is_empty() {
            let model = match &model {
                Some(model) => model,
                None => model.insert(Model::load(vault)?),
            };
            let vectors = model.embed(&inputs)?;
            ensure!(
                vectors.len() == keys.len(),
                "model returned the wrong number of embeddings"
            );
            for (key, vector) in keys.iter().zip(vectors) {
                let bytes: Vec<u8> = vector.into_iter().flat_map(f32::to_le_bytes).collect();
                insert.execute(params![key.as_slice(), bytes])?;
            }
        }
        stats.generated += keys.len();
        stats.reused += assignments.len() - keys.len();
        for (id, key) in assignments {
            assign.execute(params![key.as_slice(), id])?;
        }
    }
    if passages_changed || model_changed {
        db.execute(
            "DELETE FROM embeddings WHERE NOT EXISTS (
                SELECT 1 FROM passages WHERE passages.embedding_key = embeddings.key
             )",
            [],
        )?;
    }
    Ok(Some(stats))
}

pub fn nearest(db: &Connection, vault: &Vault, query: &str, limit: usize) -> Result<Vec<i64>> {
    let model: Option<String> =
        db.query_row("SELECT embedding_model FROM vault", [], |row| row.get(0))?;
    ensure!(
        model.as_deref() == Some(model_id().as_str()),
        "{ENABLE_HINT}"
    );
    let mut statement = db.prepare(
        "SELECT passages.id, embeddings.vector FROM passages
         JOIN embeddings ON passages.embedding_key = embeddings.key",
    )?;
    let mut rows = statement.query([])?;
    let Some(mut row) = rows.next()? else {
        return Ok(Vec::new());
    };

    let query = Model::load(vault)?.embed_query(query)?;
    let mut top = BinaryHeap::new();
    loop {
        let id = row.get(0)?;
        let vector = row.get_ref(1)?.as_blob()?;
        let (vector, remainder) = vector.as_chunks::<4>();
        ensure!(
            vector.len() == DIMENSIONS && remainder.is_empty(),
            "invalid stored embedding; use a fresh --db path and run index --embeddings"
        );
        let score = vector
            .iter()
            .zip(&query)
            .map(|(bytes, value)| f32::from_le_bytes(*bytes) * value)
            .sum::<f32>();
        ensure!(
            score.is_finite(),
            "invalid stored embedding; use a fresh --db path and run index --embeddings"
        );
        let neighbor = Neighbor { id, score };
        if top.len() < limit {
            top.push(Reverse(neighbor));
        } else if let Some(mut lowest) = top.peek_mut()
            && neighbor > lowest.0
        {
            *lowest = Reverse(neighbor);
        }

        match rows.next()? {
            Some(next) => row = next,
            None => break,
        }
    }
    Ok(top
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse(neighbor)| neighbor.id)
        .collect())
}

#[derive(Clone, Copy)]
struct Neighbor {
    id: i64,
    score: f32,
}

impl Ord for Neighbor {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| other.id.cmp(&self.id))
    }
}

impl PartialOrd for Neighbor {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Neighbor {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Neighbor {}

pub fn fuse(keywords: impl IntoIterator<Item = i64>, semantic: &[i64], limit: usize) -> Vec<i64> {
    let mut scores: HashMap<i64, (f64, usize)> = HashMap::new();
    for (index, id) in keywords.into_iter().enumerate() {
        scores.insert(id, (1.0 / (RANK_CONSTANT + index as f64 + 1.0), index));
    }
    for (index, &id) in semantic.iter().enumerate() {
        scores.entry(id).or_insert((0.0, usize::MAX)).0 +=
            1.0 / (RANK_CONSTANT + index as f64 + 1.0);
    }
    let mut ranked: Vec<_> = scores.into_iter().collect();
    ranked.sort_unstable_by(
        |(left_id, (left_score, left_keyword)), (right_id, (right_score, right_keyword))| {
            right_score
                .total_cmp(left_score)
                .then_with(|| left_keyword.cmp(right_keyword))
                .then_with(|| left_id.cmp(right_id))
        },
    );
    ranked.into_iter().take(limit).map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::fuse;

    #[test]
    fn fusion_rewards_overlap_and_prefers_keyword_on_ties() {
        assert_eq!(fuse([8, 2, 4], &[1, 2, 3], 3), [2, 8, 1]);
        assert_eq!(fuse([], &[9, 8], 1), [9]);
        assert_eq!(fuse([9, 8], &[], 2), [9, 8]);
    }
}
