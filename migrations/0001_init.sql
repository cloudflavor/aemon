-- 0001_init: docsets -> searchable SQLite corpus
create table if not exists docs (
    id          integer primary key,
    name        text not null unique,
    version     text,
    source      text,
    ingested_at text not null
);

create table if not exists pages (
    id     integer primary key,
    doc_id integer not null references docs(id) on delete cascade,
    path   text not null,
    title  text,
    kind   text,
    unique (doc_id, path)
);

create table if not exists entries (
    id      integer primary key,
    doc_id  integer not null references docs(id) on delete cascade,
    page_id integer references pages(id) on delete cascade,
    title   text not null,
    kind    text not null,
    path    text,
    ord     integer not null default 0,
    body    text not null
);

create virtual table if not exists entries_fts using fts5(
    body, title, kind,
    content = 'entries',
    content_rowid = 'id',
    tokenize = 'porter unicode61'
);

create trigger if not exists entries_ai after insert on entries begin
    insert into entries_fts(rowid, body, title, kind)
    values (new.id, new.body, new.title, new.kind);
end;

create trigger if not exists entries_ad after delete on entries begin
    insert into entries_fts(entries_fts, rowid, body, title, kind)
    values ('delete', old.id, old.body, old.title, old.kind);
end;

create trigger if not exists entries_au after update on entries begin
    insert into entries_fts(entries_fts, rowid, body, title, kind)
    values ('delete', old.id, old.body, old.title, old.kind);
    insert into entries_fts(rowid, body, title, kind)
    values (new.id, new.body, new.title, new.kind);
end;

create index if not exists entries_doc on entries(doc_id);
create index if not exists entries_page on entries(page_id);
