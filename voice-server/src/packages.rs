//! Registration quotas are derived from committed accounts under the database lock.
use crate::{
    accounts::{digest, hex, now, private, Db},
    Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use subtle::ConstantTimeEq;
use voice_server::{random, Key};

#[derive(Serialize, Deserialize)]
struct Grant {
    key: Key,
    until: u64,
    limit: usize,
}
impl Grant {
    fn id(&self) -> String {
        hex(&self.key)[..16].to_owned()
    }
    fn remaining(&self, db: &Db) -> usize {
        self.limit.saturating_sub(
            db.users
                .iter()
                .filter(|u| u.package == Some(self.key))
                .count(),
        )
    }
}
impl Db {
    fn packages(&self) -> Result<Vec<Grant>> {
        let mut grants: Vec<Grant> = match fs::read(self.dir.join("packages.json")) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e.into()),
        };
        let time = now();
        grants.retain(|g| g.until > time && g.remaining(self) > 0);
        Ok(grants)
    }
    fn write_packages(&self, grants: &[Grant]) -> Result<()> {
        let tmp = self.dir.join("packages.tmp");
        let mut f = private().truncate(true).create(true).open(&tmp)?;
        serde_json::to_writer(&mut f, grants)?;
        f.sync_all()?;
        fs::rename(tmp, self.dir.join("packages.json"))?;
        Ok(())
    }
    pub fn issue_package(&self, hours: u64, limit: usize) -> Result<Option<Value>> {
        if !(1..=8760).contains(&hours)
            || !(1..=256).contains(&limit)
            || !self.users.iter().any(|u| u.owner)
        {
            return Ok(None);
        }
        let mut grants = self.packages()?;
        if grants.len() >= 32 {
            return Ok(None);
        }
        let token = hex(&random());
        let grant = Grant {
            key: digest(&format!("D{token}")),
            until: now() + hours * 3600,
            limit,
        };
        let result = json!({"token":token,"id":grant.id()});
        grants.push(grant);
        self.write_packages(&grants)?;
        Ok(Some(result))
    }
    pub fn package_list(&self) -> Result<Value> {
        Ok(json!(self.packages()?.iter().map(|g|json!({"id":g.id(),"left":g.remaining(self),"hours":g.until.saturating_sub(now()).div_ceil(3600)})).collect::<Vec<_>>()))
    }
    pub fn revoke_package(&self, id: Option<&str>) -> Result<()> {
        let mut grants = self.packages()?;
        grants.retain(|g| id.is_some_and(|v| v != g.id()));
        self.write_packages(&grants)
    }
    pub fn package_valid(&self, code: &str) -> Result<bool> {
        let key = digest(code);
        Ok(self.users.iter().any(|u| u.owner)
            && self
                .packages()?
                .iter()
                .any(|g| bool::from(g.key.ct_eq(&key))))
    }
}

#[test]
fn expiry_and_registration_persist() -> Result<()> {
    let path = std::env::temp_dir().join(hex(&random()));
    crate::accounts::admin(&path, &["init".into()])?;
    fs::write(path.join("config.toml"), crate::resources::setup(&[])?)?;
    let grant;
    {
        let mut db = Db::open(&path)?;
        db.insert("owner".into(), String::new()).owner = true;
        let v = db.issue_package(1, 2)?.unwrap();
        grant = format!("D{}", v["token"].as_str().unwrap());
        assert_eq!(db.role(&grant)?, Some(false));
        db.insert("friend".into(), String::new()).package = Some(digest(&grant));
        db.save()?;
    }
    {
        let db = Db::open(&path)?;
        assert_eq!(db.package_list()?[0]["left"], 1);
        let mut all = db.packages()?;
        all[0].until = now();
        db.write_packages(&all)?;
        assert_eq!(db.role(&grant)?, None);
        assert!(db.package_list()?.as_array().unwrap().is_empty());
    }
    fs::remove_dir_all(path)?;
    Ok(())
}
