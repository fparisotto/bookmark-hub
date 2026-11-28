-- text_ai_status is the only state of the text AI pipeline. A NULL summary or
-- NULL tags tells which output a pending bookmark still needs.
UPDATE bookmark
SET text_ai_status = 'done'::task_status
WHERE text_ai_status = 'pending'
  AND summary_status = 'done'
  AND tag_status = 'done';

ALTER TABLE bookmark
    DROP COLUMN summary_status,
    DROP COLUMN tag_status;

INSERT INTO schema_version (version) VALUES (10);
