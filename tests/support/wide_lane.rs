//! The lane's settings with the 96 shards of 2 it ran before larry#944. A download is cut at a page
//! of 100 artifacts only past 49 shards, which the lane's one shard never plans, and the verdict
//! still completes a cut page (larry#463, ADR 0207).

/// `settings` with 96 shards of 2 mutants.
pub(crate) fn wide(settings: &str) -> String {
    settings
        .replacen("MUTANTS_PER_SHARD: 12", "MUTANTS_PER_SHARD: 2", 1)
        .replacen("MUTANTS_MAX_SHARDS: 1\n", "MUTANTS_MAX_SHARDS: 96\n", 1)
}
