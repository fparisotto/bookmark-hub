CREATE TABLE chat_session (
    session_id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    user_id UUID NOT NULL REFERENCES "user"(user_id) ON DELETE CASCADE,
    -- Empty until the first user message arrives.
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'idle' CHECK (status IN ('idle', 'running', 'error')),
    -- Why the last turn failed. Set only with status 'error'.
    error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_chat_session_user ON chat_session (user_id, updated_at DESC);

CREATE TABLE chat_message (
    session_id UUID NOT NULL REFERENCES chat_session(session_id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'tool')),
    -- Text of a user or assistant message, result of a tool call.
    content TEXT,
    -- Assistant only: [{id, name, arguments}].
    tool_calls JSONB,
    -- Tool only: the call that this row answers.
    tool_call_id TEXT,
    tool_name TEXT,
    -- The message as the model library serializes it. The chat harness sends
    -- it back to the model unchanged, with the reasoning data of the provider.
    raw JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, seq)
);

INSERT INTO schema_version (version) VALUES (11);
