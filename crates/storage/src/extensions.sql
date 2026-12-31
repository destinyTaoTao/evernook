CREATE INDEX IF NOT EXISTS evidence_user_occurred ON evidence(occurred,privacy)
    WHERE hidden=0 AND role='user' AND entry<>'@notes';
CREATE INDEX IF NOT EXISTS catalog_memory_order ON memories(known DESC,id DESC);
CREATE TABLE IF NOT EXISTS catalog_generation (key BLOB NOT NULL);
INSERT INTO catalog_generation SELECT randomblob(32) WHERE NOT EXISTS(SELECT 1 FROM catalog_generation);
CREATE TABLE IF NOT EXISTS catalog_changes (
        ceiling INTEGER NOT NULL, seq INTEGER NOT NULL, resource TEXT NOT NULL,
        operation TEXT NOT NULL, id TEXT, PRIMARY KEY (ceiling, seq)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS catalog_evidence_INSERT_0 AFTER INSERT ON evidence
                    WHEN NEW.privacy<=0 BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'evidence','upsert',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_evidence_UPDATE_0 AFTER UPDATE ON evidence
                    WHEN NEW.privacy<=0 AND NEW.hidden<>OLD.hidden AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE evidence=NEW.id) BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'evidence','remove',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_evidence_DELETE_0 BEFORE DELETE ON evidence
                    WHEN OLD.privacy<=0 AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE evidence=OLD.id) BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'evidence','remove',OLD.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_memories_INSERT_0 AFTER INSERT ON memories
                    WHEN NEW.privacy<=0 BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'memory','upsert',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_memories_UPDATE_0 AFTER UPDATE ON memories
                    WHEN NEW.privacy<=0 BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'memory','upsert',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_memories_DELETE_0 BEFORE DELETE ON memories
                    WHEN OLD.privacy<=0 BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'memory','remove',OLD.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_approval_0 AFTER INSERT ON approval_intents
            BEGIN DELETE FROM catalog_changes WHERE ceiling=0
            AND seq=(SELECT max(seq) FROM catalog_changes WHERE ceiling=0)
            AND resource='evidence' AND id=NEW.evidence AND operation='upsert'; END;
CREATE TRIGGER IF NOT EXISTS catalog_receipt_UPDATE_0
                BEFORE UPDATE OF hidden ON evidence WHEN OLD.privacy<=0 AND NEW.hidden<>OLD.hidden
                AND EXISTS (SELECT 1 FROM approval_intents WHERE evidence=OLD.id)
                AND EXISTS (SELECT 1 FROM memories m WHERE m.privacy<=0 AND (m.approval=OLD.id
                    OR m.id IN (SELECT memory FROM refs WHERE evidence=OLD.id)
                    OR m.id IN (SELECT memory FROM memory_basis WHERE evidence=OLD.id)))
                BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'projection','invalidate',NULL); END;
CREATE TRIGGER IF NOT EXISTS catalog_receipt_DELETE_0
                BEFORE DELETE ON evidence WHEN OLD.privacy<=0
                AND EXISTS (SELECT 1 FROM approval_intents WHERE evidence=OLD.id)
                AND EXISTS (SELECT 1 FROM memories m WHERE m.privacy<=0 AND (m.approval=OLD.id
                    OR m.id IN (SELECT memory FROM refs WHERE evidence=OLD.id)
                    OR m.id IN (SELECT memory FROM memory_basis WHERE evidence=OLD.id)))
                BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'projection','invalidate',NULL); END;
CREATE TRIGGER IF NOT EXISTS catalog_shadow_INSERT AFTER INSERT ON memories
                    WHEN NEW.privacy=1 AND NEW.state='active' AND EXISTS(
                    SELECT 1 FROM memories WHERE kind=NEW.kind AND slot=NEW.slot
                    AND state='active' AND privacy=0)
                    BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'projection','invalidate',NULL); END;
CREATE TRIGGER IF NOT EXISTS catalog_shadow_UPDATE AFTER UPDATE ON memories
                    WHEN NEW.privacy=1 AND NEW.state='active' AND EXISTS(
                    SELECT 1 FROM memories WHERE kind=NEW.kind AND slot=NEW.slot
                    AND state='active' AND privacy=0)
                    BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'projection','invalidate',NULL); END;
CREATE TRIGGER IF NOT EXISTS catalog_shadow_DELETE AFTER DELETE ON memories
                    WHEN OLD.privacy=1 AND OLD.state='active' AND EXISTS(
                    SELECT 1 FROM memories WHERE kind=OLD.kind AND slot=OLD.slot
                    AND state='active' AND privacy=0)
                    BEGIN INSERT INTO catalog_changes VALUES (0,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=0),
                'projection','invalidate',NULL); END;
CREATE TRIGGER IF NOT EXISTS catalog_evidence_INSERT_1 AFTER INSERT ON evidence
                    WHEN NEW.privacy<=1 BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'evidence','upsert',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_evidence_UPDATE_1 AFTER UPDATE ON evidence
                    WHEN NEW.privacy<=1 AND NEW.hidden<>OLD.hidden AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE evidence=NEW.id) BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'evidence','remove',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_evidence_DELETE_1 BEFORE DELETE ON evidence
                    WHEN OLD.privacy<=1 AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE evidence=OLD.id) BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'evidence','remove',OLD.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_memories_INSERT_1 AFTER INSERT ON memories
                    WHEN NEW.privacy<=1 BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'memory','upsert',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_memories_UPDATE_1 AFTER UPDATE ON memories
                    WHEN NEW.privacy<=1 BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'memory','upsert',NEW.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_memories_DELETE_1 BEFORE DELETE ON memories
                    WHEN OLD.privacy<=1 BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'memory','remove',OLD.id); END;
CREATE TRIGGER IF NOT EXISTS catalog_approval_1 AFTER INSERT ON approval_intents
            BEGIN DELETE FROM catalog_changes WHERE ceiling=1
            AND seq=(SELECT max(seq) FROM catalog_changes WHERE ceiling=1)
            AND resource='evidence' AND id=NEW.evidence AND operation='upsert'; END;
CREATE TRIGGER IF NOT EXISTS catalog_receipt_UPDATE_1
                BEFORE UPDATE OF hidden ON evidence WHEN OLD.privacy<=1 AND NEW.hidden<>OLD.hidden
                AND EXISTS (SELECT 1 FROM approval_intents WHERE evidence=OLD.id)
                AND EXISTS (SELECT 1 FROM memories m WHERE m.privacy<=1 AND (m.approval=OLD.id
                    OR m.id IN (SELECT memory FROM refs WHERE evidence=OLD.id)
                    OR m.id IN (SELECT memory FROM memory_basis WHERE evidence=OLD.id)))
                BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'projection','invalidate',NULL); END;
CREATE TRIGGER IF NOT EXISTS catalog_receipt_DELETE_1
                BEFORE DELETE ON evidence WHEN OLD.privacy<=1
                AND EXISTS (SELECT 1 FROM approval_intents WHERE evidence=OLD.id)
                AND EXISTS (SELECT 1 FROM memories m WHERE m.privacy<=1 AND (m.approval=OLD.id
                    OR m.id IN (SELECT memory FROM refs WHERE evidence=OLD.id)
                    OR m.id IN (SELECT memory FROM memory_basis WHERE evidence=OLD.id)))
                BEGIN INSERT INTO catalog_changes VALUES (1,
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling=1),
                'projection','invalidate',NULL); END;
CREATE INDEX IF NOT EXISTS catalog_future_valid ON memories(privacy,valid)
            WHERE state='active' AND valid>decided;
CREATE INDEX IF NOT EXISTS catalog_future_expires ON memories(privacy,expires)
            WHERE state='active' AND expires>decided;
CREATE INDEX IF NOT EXISTS catalog_future_blocks ON fact_blocks(valid DESC) WHERE valid>known;
CREATE TABLE IF NOT EXISTS memory_topics(memory TEXT PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE,
               topic TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS topics_by_name ON memory_topics(topic,memory);
INSERT INTO memory_topics SELECT id, CASE kind WHEN 'soul' THEN '助理设定' WHEN 'user' THEN '沟通偏好' WHEN 'active' THEN '待办事项' WHEN 'care' THEN '待办事项' WHEN 'episode' THEN '共同经历' WHEN 'fact' THEN '事实资料' WHEN 'insight' THEN '经验方法' WHEN 'experience' THEN '经验方法' END FROM memories WHERE NOT EXISTS(SELECT 1 FROM memory_topics WHERE memory=memories.id);
CREATE TRIGGER IF NOT EXISTS assign_memory_topic AFTER INSERT ON memories BEGIN
               INSERT INTO memory_topics VALUES (NEW.id, CASE NEW.kind WHEN 'soul' THEN '助理设定' WHEN 'user' THEN '沟通偏好' WHEN 'active' THEN '待办事项' WHEN 'care' THEN '待办事项' WHEN 'episode' THEN '共同经历' WHEN 'fact' THEN '事实资料' WHEN 'insight' THEN '经验方法' WHEN 'experience' THEN '经验方法' END); END;
CREATE TABLE IF NOT EXISTS evidence_clock(evidence TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE,local_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS job_outcomes(
    id TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    state TEXT NOT NULL, at TEXT NOT NULL, cutoff TEXT NOT NULL,
    accepted INTEGER NOT NULL, rejected INTEGER NOT NULL, error TEXT);
CREATE TABLE IF NOT EXISTS micro_processed(
        evidence TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE);
CREATE TABLE IF NOT EXISTS micro_progress(
        evidence TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE,
        next_offset INTEGER NOT NULL CHECK(next_offset>=0));
CREATE TABLE IF NOT EXISTS dream_partitions(
        job TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        privacy INTEGER NOT NULL CHECK(privacy IN (0,1)), state TEXT NOT NULL,
        PRIMARY KEY(job,privacy));
CREATE TABLE IF NOT EXISTS run_attempts(
        seq INTEGER PRIMARY KEY, job TEXT NOT NULL REFERENCES jobs(id), lease TEXT NOT NULL,
        started TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS run_results(
        run INTEGER PRIMARY KEY REFERENCES run_attempts(seq), state TEXT NOT NULL, at TEXT NOT NULL,
        accepted INTEGER NOT NULL, conversion_rejected INTEGER NOT NULL, validation_rejected INTEGER NOT NULL,
        error TEXT, retry_at TEXT);
CREATE TABLE IF NOT EXISTS run_inputs(
        run INTEGER NOT NULL REFERENCES run_attempts(seq),
        evidence TEXT NOT NULL REFERENCES evidence(id) ON DELETE CASCADE, PRIMARY KEY(run,evidence));
CREATE TABLE IF NOT EXISTS run_memories(
        run INTEGER NOT NULL REFERENCES run_attempts(seq), role TEXT NOT NULL,
        memory TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, PRIMARY KEY(run,role,memory));
CREATE TABLE IF NOT EXISTS run_rejections(
        run INTEGER NOT NULL REFERENCES run_attempts(seq), reason TEXT NOT NULL, count INTEGER NOT NULL,
        PRIMARY KEY(run,reason));
CREATE TABLE IF NOT EXISTS dream_schedule(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), at TEXT, last_day TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS dream_merges(
    derived TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    parent TEXT NOT NULL UNIQUE REFERENCES memories(id) ON DELETE CASCADE,
    PRIMARY KEY(derived,parent));
CREATE INDEX IF NOT EXISTS run_memory_exposure ON run_memories(memory,run DESC)
                              WHERE role='context';
CREATE INDEX IF NOT EXISTS run_attempts_job ON run_attempts(job,seq DESC);

CREATE TABLE IF NOT EXISTS recall_heat(
    id TEXT PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE, hits INTEGER NOT NULL, seen TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS view_exports(name TEXT PRIMARY KEY, digest TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS catalog_prune_floor(
    ceiling INTEGER PRIMARY KEY, floor INTEGER NOT NULL);
