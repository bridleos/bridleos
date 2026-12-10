use async_trait::async_trait;
use bridle_store::EMBEDDING_DIM;

/// Trait for generating fixed-dimension text embeddings (offline baseline or model upgrade).
#[async_trait]
pub trait Embedder: Send + Sync {
    async fn embed(&self, text: &str) -> Vec<f32>;
}

/// Zero-dependency offline feature-hashing embedder (64-dim L2-normalized).
///
/// Combines lowercase word unigrams and character trigrams via FNV-1a signed
/// hashing so semantically similar phrases cluster cleanly in `libSQL` `F32_BLOB(64)`
/// without requiring network access or external weights.
#[derive(Debug, Default, Clone)]
pub struct LocalHashEmbedder;

impl LocalHashEmbedder {
    pub fn embed_sync(text: &str) -> Vec<f32> {
        let mut vec = vec![0.0f32; EMBEDDING_DIM];
        let lower = text.to_lowercase();

        for token in lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| t.len() >= 2)
        {
            Self::accumulate(&mut vec, token.as_bytes(), 1.0);
            let bytes = token.as_bytes();
            if bytes.len() >= 3 {
                for tri in bytes.windows(3) {
                    Self::accumulate(&mut vec, tri, 0.35);
                }
            }
        }

        // L2 normalize so cosine distance is well-defined even for short inputs.
        let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in &mut vec {
                *v /= norm;
            }
        } else {
            vec[0] = 1.0;
        }
        vec
    }

    fn accumulate(vec: &mut [f32], bytes: &[u8], weight: f32) {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        let idx = (h as usize) % EMBEDDING_DIM;
        let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
        vec[idx] += sign * weight;
    }
}

#[async_trait]
impl Embedder for LocalHashEmbedder {
    async fn embed(&self, text: &str) -> Vec<f32> {
        Self::embed_sync(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine_sim(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn similar_texts_have_higher_cosine_similarity() {
        let song_a = LocalHashEmbedder::embed_sync("render guitar chord sheet to dark html");
        let song_b = LocalHashEmbedder::embed_sync("render song chords into html preview");
        let godot = LocalHashEmbedder::embed_sync("compile godot shader physics rigidbody");

        assert!(cosine_sim(&song_a, &song_b) > cosine_sim(&song_a, &godot));
    }
}
