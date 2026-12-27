use evernook_memory::{owner, propose, rpc};
use evernook_storage::{Ledger, Result, id};
use serde_json::{Value, json};
use tempfile::TempDir;

pub struct Fixture {
    _dir: TempDir,
    pub ledger: Ledger,
    pub writer: String,
    pub reader: String,
}

impl Fixture {
    pub fn create() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::create(dir.path().join("fixture")).unwrap();
        let writer = ledger.pair("fixture-writer", &["capture"]).unwrap();
        let reader = ledger.pair("fixture-reader", &["recall"]).unwrap();
        Self {
            _dir: dir,
            ledger,
            writer,
            reader,
        }
    }

    pub fn owner(&self, op: &str, args: Value) -> Result<Value> {
        owner(&self.ledger, op, &args)
    }

    pub fn recall(&self, op: &str, args: Value) -> Result<Value> {
        rpc(&self.ledger, &self.reader, op, &args)
    }

    pub fn capture(&self, body: &str) -> Value {
        self.ledger
            .capture(
                &self.writer,
                &json!({"session":"s","source":id(),"role":"user","text":body}),
            )
            .unwrap()["id"]
            .clone()
    }

    pub fn draft(&self, kind: &str, slot: &str, body: &str, extra: Value) -> Result<String> {
        let source = self.capture(body);
        let mut d = json!({"kind":kind,"slot":slot,"text":body,"refs":[{
            "id":source,"start":0,"end":body.chars().count(),"quote":body
        }]});
        d.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.ledger.write(|db| propose(db, &d))
    }

    pub fn adopt(&self, kind: &str, slot: &str, body: &str, extra: Value) -> String {
        let key = self.draft(kind, slot, body, extra).unwrap();
        self.owner("owner_decide", json!({"id":key,"accept":true}))
            .unwrap();
        key
    }
}
