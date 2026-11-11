-- 0004: cache of model-expanded query variants (one row per query hash)
create table if not exists expand_cache (
    qhash    text primary key,
    variants text not null,
    at       text not null
);
