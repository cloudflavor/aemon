-- 0008: how much of a corpus carries an LLM summary.
-- Summaries are only allowed to influence ranking when a corpus is nearly fully
-- enriched; partial coverage promoted the few summarised chunks over better ones.
alter table docs add column summary_coverage real not null default 0.0;
