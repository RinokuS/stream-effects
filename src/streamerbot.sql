CREATE TABLE binding (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    broadcaster TEXT NOT NULL,
    reward TEXT NOT NULL,
    reward_group TEXT NOT NULL,
    preset TEXT NOT NULL CHECK (preset IN ('blur', 'sensitivity')),
    original_pause INTEGER CHECK (original_pause IN (0, 1)),
    pause_phase TEXT NOT NULL DEFAULT 'none'
        CHECK (pause_phase IN ('none','requesting','owned','held_manual','releasing','uncertain')),
    owner TEXT,
    review INTEGER NOT NULL DEFAULT 0 CHECK(review >= 0),
    conflict INTEGER NOT NULL DEFAULT 0 CHECK(conflict IN (0,1)),
    CHECK (pause_phase != 'held_manual' OR (original_pause IS 0 AND owner IS NULL)),
    CHECK (pause_phase NOT IN ('owned','releasing')
        OR (original_pause IS 0 AND owner IS NOT NULL AND length(owner) > 0))
) STRICT;

ALTER TABLE operations ADD COLUMN manual_result TEXT
    CHECK (manual_result IS NULL OR
        (manual_result IN ('CANCELED','FULFILLED') AND manual_result IS desired));

CREATE TRIGGER immutable_manual BEFORE UPDATE OF manual_result ON operations
WHEN OLD.manual_result IS NOT NULL AND NEW.manual_result IS NOT OLD.manual_result
BEGIN
    SELECT RAISE(ABORT, 'Ручной итог уже записан');
END;

UPDATE session SET manual_check = 1;

CREATE TRIGGER IF NOT EXISTS immutable_result BEFORE UPDATE ON operations
WHEN (OLD.desired IS NOT NULL AND NEW.desired IS NOT OLD.desired)
  OR (OLD.observed IN ('FULFILLED','CANCELED') AND NEW.observed IS NOT OLD.observed)
BEGIN
    SELECT RAISE(ABORT, 'Результат уже зафиксирован');
END;
