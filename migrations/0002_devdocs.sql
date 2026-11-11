-- 0002_devdocs: docsets carry library + version + release
alter table docs add column library text;
alter table docs add column release text;
alter table docs add column kind text;

create index if not exists docs_library on docs(library);
