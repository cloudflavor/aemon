-- 0003: LLM summaries + underscore-safe tokenizer + rerank cache
--
-- `tokenchars '_'` keeps `unwrap_or_else`, `sort_by`, `max_connections` as
-- single tokens, which is what symbol and flag lookups need. Rebuilding the
-- FTS table is required because the tokenizer is a table property.

alter table entries add column summary text;

drop trigger if exists entries_ai;
drop trigger if exists entries_ad;
drop trigger if exists entries_au;
drop table if exists entries_fts;

create virtual table entries_fts using fts5(
    body, title, kind, summary,
    content = 'entries',
    content_rowid = 'id',
    tokenize = 'porter unicode61 tokenchars ''_'''
);

insert into entries_fts(rowid, body, title, kind, summary)
select id, body, title, kind, coalesce(summary, '') from entries;

create trigger entries_ai after insert on entries begin
    insert into entries_fts(rowid, body, title, kind, summary)
    values (new.id, new.body, new.title, new.kind, coalesce(new.summary, ''));
end;

create trigger entries_ad after delete on entries begin
    insert into entries_fts(entries_fts, rowid, body, title, kind, summary)
    values ('delete', old.id, old.body, old.title, old.kind, coalesce(old.summary, ''));
end;

create trigger entries_au after update on entries begin
    insert into entries_fts(entries_fts, rowid, body, title, kind, summary)
    values ('delete', old.id, old.body, old.title, old.kind, coalesce(old.summary, ''));
    insert into entries_fts(rowid, body, title, kind, summary)
    values (new.id, new.body, new.title, new.kind, coalesce(new.summary, ''));
end;

create table if not exists rerank_cache (
    qhash    text    not null,
    entry_id integer not null,
    rank     integer not null,
    primary key (qhash, entry_id)
);

create table if not exists enrich_state (
    doc_id integer not null,
    entry_id integer not null,
    at     text not null,
    primary key (doc_id, entry_id)
);
