-- The chat harness replaces the RAG feature. The stored RAG sessions are
-- not kept.
DROP TABLE rag_session;

INSERT INTO schema_version (version) VALUES (12);
