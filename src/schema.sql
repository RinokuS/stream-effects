CREATE TABLE operations (
    seq INTEGER PRIMARY KEY,
    source TEXT NOT NULL CHECK (trim(source) <> ''),
    kind TEXT NOT NULL CHECK (kind IN ('points', 'donation')),
    operation_id TEXT NOT NULL CHECK (trim(operation_id) <> ''),
    reward_id TEXT,
    preset TEXT NOT NULL,
    resource TEXT NOT NULL,
    phase TEXT NOT NULL CHECK (phase IN ('waiting', 'reserved', 'armed', 'active', 'blocked', 'done')),
    snapshot INTEGER,
    started_ms INTEGER CHECK (started_ms >= 0),
    ended_ms INTEGER CHECK (ended_ms >= 0),
    elapsed_ms INTEGER CHECK (elapsed_ms >= 0),
    reason TEXT,
    review INTEGER CHECK (review IN (0, 1)),
    desired TEXT CHECK (desired IN ('CANCELED', 'FULFILLED')),
    observed TEXT CHECK (observed IN ('CANCELED', 'FULFILLED', 'UNFULFILLED')),
    UNIQUE (source, kind, operation_id),
    CHECK ((preset = 'blur' AND resource = 'screen')
        OR (preset = 'sensitivity' AND resource = 'mouse')),
    CHECK (phase NOT IN ('armed', 'active', 'blocked') OR snapshot IS NOT NULL),
    CHECK ((kind = 'points' AND reward_id IS NOT NULL AND trim(reward_id) <> '' AND review IS NULL)
        OR (kind = 'donation' AND reward_id IS NULL AND desired IS NULL AND observed IS NULL))
) STRICT;

CREATE UNIQUE INDEX one_holder_per_resource ON operations (resource)
    WHERE phase IN ('reserved', 'armed', 'active', 'blocked');

CREATE TABLE session (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    clean_exit INTEGER NOT NULL DEFAULT 1 CHECK (clean_exit IN (0, 1)),
    stopped INTEGER NOT NULL DEFAULT 0 CHECK (stopped IN (0, 1)),
    original_pause INTEGER CHECK (original_pause IN (0, 1)),
    own_pause INTEGER NOT NULL DEFAULT 0 CHECK (own_pause IN (0, 1)),
    manual_check INTEGER NOT NULL DEFAULT 0 CHECK (manual_check IN (0, 1)),
    payment_check INTEGER NOT NULL DEFAULT 0 CHECK (payment_check IN (0, 1))
) STRICT;

INSERT INTO session (id) VALUES (1);
