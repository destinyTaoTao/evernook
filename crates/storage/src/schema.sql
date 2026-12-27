CREATE TABLE ledger(identity TEXT PRIMARY KEY, fingerprint_key BLOB NOT NULL);
CREATE TABLE clients(token_hash BLOB PRIMARY KEY, entry TEXT NOT NULL UNIQUE, scopes TEXT NOT NULL,
    rpc_key BLOB NOT NULL);
CREATE TABLE evidence(
    id TEXT PRIMARY KEY, entry TEXT NOT NULL, session TEXT NOT NULL, branch TEXT NOT NULL,
    source TEXT NOT NULL, role TEXT NOT NULL, occurred TEXT NOT NULL, recorded TEXT NOT NULL,
    privacy INTEGER NOT NULL CHECK(privacy BETWEEN 0 AND 2), body TEXT, fingerprint BLOB NOT NULL,
    hidden INTEGER NOT NULL DEFAULT 0, UNIQUE(entry,session,branch,source)
);
CREATE INDEX evidence_session ON evidence(entry,session,branch,recorded);
CREATE INDEX evidence_recorded ON evidence(recorded);
CREATE VIRTUAL TABLE original_search USING fts5(id UNINDEXED, terms);
CREATE TABLE vault(singleton INTEGER PRIMARY KEY CHECK(singleton=1), public BLOB NOT NULL,
    salt BLOB NOT NULL, key_box BLOB NOT NULL);
CREATE TABLE secret_evidence(id TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE, box BLOB NOT NULL);
CREATE TABLE stream_chunks(
    entry TEXT NOT NULL, session TEXT NOT NULL, branch TEXT NOT NULL, source TEXT NOT NULL, part INTEGER NOT NULL,
    body TEXT NOT NULL, fingerprint BLOB NOT NULL, hold BLOB NOT NULL, finished INTEGER NOT NULL,
    PRIMARY KEY(entry,session,branch,source,part)
);
CREATE TABLE approval_intents(
    evidence TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE, proposal TEXT NOT NULL, accepted INTEGER NOT NULL);
CREATE TABLE pins(id TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE);
CREATE TABLE controls(id TEXT PRIMARY KEY, kind TEXT NOT NULL, target TEXT NOT NULL, recorded TEXT NOT NULL);
CREATE TABLE purged_sources(entry TEXT, session TEXT, branch TEXT, source TEXT,
    PRIMARY KEY(entry,session,branch,source));
CREATE TABLE jobs(id TEXT PRIMARY KEY, kind TEXT NOT NULL, entry TEXT, session TEXT, branch TEXT, due TEXT NOT NULL,
    cutoff TEXT NOT NULL, finished TEXT, retry TEXT, failures INTEGER NOT NULL DEFAULT 0,
    lease TEXT, lease_until TEXT);
CREATE INDEX jobs_pending ON jobs(kind,finished,due);
CREATE TABLE memories(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, kind TEXT NOT NULL,
    slot TEXT NOT NULL, body TEXT NOT NULL, action TEXT NOT NULL, privacy INTEGER NOT NULL,
    valid TEXT NOT NULL, known TEXT NOT NULL, expires TEXT, target TEXT,
    state TEXT NOT NULL, approval TEXT UNIQUE REFERENCES evidence(id) ON DELETE CASCADE, decided TEXT, base TEXT,
    FOREIGN KEY(target) REFERENCES memories(id) ON DELETE CASCADE
);
CREATE TABLE fact_blocks(slot TEXT NOT NULL,valid TEXT NOT NULL,known TEXT NOT NULL,cutoff INTEGER NOT NULL);
CREATE INDEX fact_blocks_slot ON fact_blocks(slot,valid,known);
CREATE TABLE memory_blocks(kind TEXT NOT NULL,slot TEXT NOT NULL,cutoff INTEGER NOT NULL,PRIMARY KEY(kind,slot));
CREATE INDEX memories_approval ON memories(approval);
CREATE INDEX memories_slot ON memories(kind,slot,state,seq);
CREATE TABLE refs(
    memory TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    evidence TEXT NOT NULL REFERENCES evidence(id) ON DELETE CASCADE,
    start INTEGER NOT NULL, end INTEGER NOT NULL, PRIMARY KEY(memory,evidence,start,end)
);
CREATE INDEX refs_evidence ON refs(evidence);
CREATE TABLE memory_basis(
    memory TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    evidence TEXT NOT NULL REFERENCES evidence(id) ON DELETE CASCADE, PRIMARY KEY(memory,evidence)
);
CREATE INDEX memory_basis_evidence ON memory_basis(evidence);
CREATE VIRTUAL TABLE memory_search USING fts5(id UNINDEXED, terms);
INSERT INTO original_search(original_search,rank) VALUES ('secure-delete',1);
INSERT INTO memory_search(memory_search,rank) VALUES ('secure-delete',1);
PRAGMA application_id=0x45564e4b;
PRAGMA user_version=1;
