-- 0006: crawler state
create table if not exists crawl_sources (
    id           integer primary key,
    name         text not null unique,
    base_url     text not null,
    sitemap_url  text,
    include      text not null default '',
    exclude      text,
    max_pages    integer not null default 400,
    delay_ms     integer not null default 250,
    last_run     text,
    last_status  text,
    pages_seen   integer not null default 0,
    pages_new    integer not null default 0,
    pages_changed integer not null default 0
);

create table if not exists crawl_pages (
    url          text primary key,
    source       text not null,
    etag         text,
    last_modified text,
    content_hash text,
    status       integer,
    fetched_at   text not null
);

create index if not exists crawl_pages_source on crawl_pages(source);
