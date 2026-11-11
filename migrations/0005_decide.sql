-- 0005: cache of model routing decisions (one row per query hash)
create table if not exists decision_cache (
    qhash text primary key,
    plan  text not null,
    at    text not null
);

-- ingest-side chunk labels (nav / boilerplate / content / example)
create table if not exists prune_state (
    entry_id integer primary key,
    class    text not null,
    at       text not null
);
