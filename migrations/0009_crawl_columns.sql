-- 0009: the crawler's counters said what they did not mean.
--   pages_seen -> pages_discovered  (URLs found in the sitemap)
--   pages_new  -> pages_fetched     (pages actually fetched this pass)
alter table crawl_sources rename column pages_seen to pages_discovered;
alter table crawl_sources rename column pages_new  to pages_fetched;
