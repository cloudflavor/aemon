-- 0007: provenance — how each corpus is reproduced, and under what licence
alter table docs add column source_path text;
alter table docs add column license text;
alter table docs add column attribution text;
