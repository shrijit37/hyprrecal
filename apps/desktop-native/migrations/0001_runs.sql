-- Forward-only, idempotent migration: capture-run records.
-- {{schema}} is replaced with the validated configured schema.
CREATE TABLE IF NOT EXISTS {{schema}}.runs (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    payload jsonb NOT NULL
);

CREATE INDEX IF NOT EXISTS runs_recorded_at_idx
    ON {{schema}}.runs (recorded_at DESC);

CREATE INDEX IF NOT EXISTS runs_status_idx
    ON {{schema}}.runs ((payload->>'status'));
