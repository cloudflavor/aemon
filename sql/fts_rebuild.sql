-- Maintenance SQL used by `aemon compact`.
-- Historical note: migrations/0003_llm_fts.sql created the same schema; migrations
-- are frozen, so the rebuild lives here for corpus clean-ups.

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
