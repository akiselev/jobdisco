use crate::config::ensure_parent;
use crate::model::{CorpusStats, FetchMode, Job, JobDraft, JobQuery, JobStatus, Tenant, TenantDraft};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Db { path: PathBuf }

impl Db {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        ensure_parent(&path)?;
        let db = Self { path };
        let conn = db.connection()?;
        db.migrate(&conn)?;
        Ok(db)
    }

    pub fn path(&self) -> &Path { &self.path }

    fn connection(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path).with_context(|| format!("open sqlite {}", self.path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        Ok(conn)
    }

    fn migrate(&self, conn: &Connection) -> Result<()> {
        conn.execute_batch(r#"
        CREATE TABLE IF NOT EXISTS meta (
          key TEXT PRIMARY KEY,
          value TEXT NOT NULL
        );
        INSERT INTO meta(key,value) VALUES('schema_version','1') ON CONFLICT(key) DO NOTHING;

        CREATE TABLE IF NOT EXISTS tenants (
          id TEXT PRIMARY KEY,
          ats TEXT NOT NULL,
          tenant_key TEXT NOT NULL,
          careers_url TEXT NOT NULL,
          company_domain TEXT,
          company_name TEXT,
          discovered_from TEXT NOT NULL,
          fetch_mode TEXT NOT NULL DEFAULT 'auto',
          first_seen_at TEXT NOT NULL,
          last_seen_at TEXT NOT NULL,
          last_scanned_at TEXT,
          next_scan_at TEXT,
          active_job_count INTEGER NOT NULL DEFAULT 0,
          active INTEGER NOT NULL DEFAULT 1,
          failure_streak INTEGER NOT NULL DEFAULT 0,
          blocked_until TEXT,
          last_error TEXT,
          metadata_json TEXT NOT NULL DEFAULT '{}',
          UNIQUE(ats, tenant_key)
        );
        CREATE INDEX IF NOT EXISTS tenants_due_idx ON tenants(active, next_scan_at, blocked_until);
        CREATE INDEX IF NOT EXISTS tenants_ats_idx ON tenants(ats, tenant_key);

        CREATE TABLE IF NOT EXISTS jobs (
          id TEXT PRIMARY KEY,
          tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
          external_id TEXT NOT NULL,
          canonical_url TEXT NOT NULL,
          apply_url TEXT NOT NULL,
          company TEXT NOT NULL,
          title TEXT NOT NULL,
          description TEXT NOT NULL,
          location TEXT,
          remote INTEGER,
          department TEXT,
          employment_type TEXT,
          compensation TEXT,
          published_at TEXT,
          first_seen_at TEXT NOT NULL,
          last_seen_at TEXT NOT NULL,
          active INTEGER NOT NULL DEFAULT 1,
          status TEXT NOT NULL DEFAULT 'new',
          tags_json TEXT NOT NULL DEFAULT '[]',
          notes TEXT,
          raw_json TEXT NOT NULL DEFAULT '{}',
          content_hash TEXT NOT NULL,
          UNIQUE(tenant_id, external_id)
        );
        CREATE INDEX IF NOT EXISTS jobs_status_idx ON jobs(status, active, last_seen_at DESC);
        CREATE INDEX IF NOT EXISTS jobs_tenant_idx ON jobs(tenant_id, active, last_seen_at DESC);
        CREATE INDEX IF NOT EXISTS jobs_company_title_idx ON jobs(company, title);
        CREATE INDEX IF NOT EXISTS jobs_url_idx ON jobs(canonical_url);
        CREATE INDEX IF NOT EXISTS jobs_seen_idx ON jobs(last_seen_at DESC, id DESC);

        CREATE TABLE IF NOT EXISTS events (
          seq INTEGER PRIMARY KEY AUTOINCREMENT,
          entity_kind TEXT NOT NULL,
          entity_id TEXT NOT NULL,
          event TEXT NOT NULL,
          payload_json TEXT,
          at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS events_entity_idx ON events(entity_kind, entity_id, seq DESC);

        CREATE TABLE IF NOT EXISTS host_state (
          host TEXT PRIMARY KEY,
          next_allowed_at TEXT,
          failure_streak INTEGER NOT NULL DEFAULT 0,
          blocked_until TEXT,
          last_status INTEGER,
          last_error TEXT,
          updated_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS settings (
          key TEXT PRIMARY KEY,
          value TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        "#)?;
        Ok(())
    }

    pub fn upsert_tenant(&self, draft: &TenantDraft) -> Result<Tenant> {
        self.upsert_tenants(std::slice::from_ref(draft))?.into_iter().next().context("tenant upsert produced no row")
    }

    /// Bulk upsert in a single transaction. Used by URL-list imports: one
    /// autocommit statement per tenant starves the daemon at ~20k rows.
    pub fn upsert_tenants(&self, drafts: &[TenantDraft]) -> Result<Vec<Tenant>> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let now = ts(Utc::now());
        let mut out = Vec::with_capacity(drafts.len());
        for draft in drafts {
            let id = format!("tenant_{}", Uuid::new_v4());
            tx.execute(r#"
              INSERT INTO tenants(id,ats,tenant_key,careers_url,company_domain,company_name,discovered_from,fetch_mode,first_seen_at,last_seen_at,metadata_json)
              VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?10)
              ON CONFLICT(ats,tenant_key) DO UPDATE SET
                careers_url=excluded.careers_url,
                company_domain=COALESCE(excluded.company_domain,tenants.company_domain),
                company_name=COALESCE(excluded.company_name,tenants.company_name),
                last_seen_at=excluded.last_seen_at,
                active=1,
                metadata_json=CASE WHEN excluded.metadata_json='{}' THEN tenants.metadata_json ELSE excluded.metadata_json END
            "#, params![id, draft.ats.as_str(), draft.tenant_key, draft.careers_url, draft.company_domain, draft.company_name,
                        draft.discovered_from, draft.fetch_mode.as_str(), now, serde_json::to_string(&draft.metadata)?])?;
            let tenant = tx.query_row("SELECT * FROM tenants WHERE ats=?1 AND tenant_key=?2", params![draft.ats.as_str(), draft.tenant_key], tenant_from_row)?;
            tx.execute("INSERT INTO events(entity_kind,entity_id,event,payload_json,at) VALUES('tenant',?1,'discovered',?2,?3)",
                       params![tenant.id, serde_json::json!({"source": draft.discovered_from, "ats": draft.ats, "tenant_key": draft.tenant_key}).to_string(), now])?;
            out.push(tenant);
        }
        tx.commit()?;
        Ok(out)
    }

    pub fn list_tenants(&self, active_only: bool, limit: usize) -> Result<Vec<Tenant>> {
        let conn = self.connection()?;
        let sql = if active_only {
            "SELECT * FROM tenants WHERE active=1 ORDER BY COALESCE(next_scan_at,'') ASC,last_seen_at DESC LIMIT ?1"
        } else {
            "SELECT * FROM tenants ORDER BY last_seen_at DESC LIMIT ?1"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([limit as i64], tenant_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_tenant(&self, id_or_key: &str) -> Result<Option<Tenant>> {
        let conn = self.connection()?;
        if let Some((ats, key)) = id_or_key.split_once(':') {
            return Ok(conn.query_row("SELECT * FROM tenants WHERE ats=?1 AND tenant_key=?2", params![ats, key], tenant_from_row).optional()?);
        }
        Ok(conn.query_row("SELECT * FROM tenants WHERE id=?1", [id_or_key], tenant_from_row).optional()?)
    }

    pub fn delete_tenant(&self, id_or_key: &str) -> Result<usize> {
        let conn = self.connection()?;
        let id = if let Some((ats, key)) = id_or_key.split_once(':') {
            conn.query_row("SELECT id FROM tenants WHERE ats=?1 AND tenant_key=?2", params![ats, key], |r| r.get::<_, String>(0)).optional()?
        } else {
            conn.query_row("SELECT id FROM tenants WHERE id=?1 OR tenant_key=?2", params![id_or_key, id_or_key], |r| r.get::<_, String>(0)).optional()?
        }.context("tenant not found")?;
        // jobs.tenant_id has ON DELETE CASCADE; event history is retained.
        Ok(conn.execute("DELETE FROM tenants WHERE id=?1", [&id])?)
    }

    pub fn set_tenant_fetch_mode(&self, id_or_key: &str, mode: FetchMode) -> Result<Tenant> {
        let tenant = self.get_tenant(id_or_key)?.context("tenant not found")?;
        let conn = self.connection()?;
        conn.execute("UPDATE tenants SET fetch_mode=?1,last_seen_at=?2 WHERE id=?3", params![mode.as_str(), ts(Utc::now()), tenant.id])?;
        self.get_tenant(&tenant.id)?.context("tenant disappeared")
    }

    pub fn enrich_tenant(&self, tenant_id: &str, company_name: Option<&str>, company_domain: Option<&str>) -> Result<()> {
        let conn = self.connection()?;
        conn.execute("UPDATE tenants SET company_name=COALESCE(company_name,?1),company_domain=COALESCE(company_domain,?2) WHERE id=?3",
                     params![company_name, company_domain, tenant_id])?;
        Ok(())
    }

    pub fn due_tenants(&self, limit: usize) -> Result<Vec<Tenant>> {
        let conn = self.connection()?;
        let now = ts(Utc::now());
        let mut stmt = conn.prepare(r#"
          SELECT * FROM tenants
          WHERE active=1
            AND (next_scan_at IS NULL OR next_scan_at <= ?1)
            AND (blocked_until IS NULL OR blocked_until <= ?1)
          ORDER BY COALESCE(next_scan_at,'') ASC, last_seen_at DESC LIMIT ?2
        "#)?;
        let rows = stmt.query_map(params![now, limit as i64], tenant_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn replace_tenant_jobs(&self, tenant: &Tenant, jobs: &[JobDraft]) -> Result<usize> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let now = ts(Utc::now());
        let mut changed = 0usize;
        let mut seen = Vec::with_capacity(jobs.len());
        for job in jobs {
            let external_id = if job.external_id.trim().is_empty() { short_hash(&job.canonical_url) } else { job.external_id.clone() };
            let hash = job_hash(job)?;
            seen.push(external_id.clone());
            let old_hash: Option<String> = tx.query_row(
                "SELECT content_hash FROM jobs WHERE tenant_id=?1 AND external_id=?2",
                params![tenant.id, external_id], |r| r.get(0)
            ).optional()?;
            if old_hash.as_deref() != Some(hash.as_str()) { changed += 1; }
            tx.execute(r#"
              INSERT INTO jobs(id,tenant_id,external_id,canonical_url,apply_url,company,title,description,location,remote,department,employment_type,compensation,published_at,first_seen_at,last_seen_at,active,raw_json,content_hash)
              VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?15,1,?16,?17)
              ON CONFLICT(tenant_id,external_id) DO UPDATE SET
                canonical_url=excluded.canonical_url,apply_url=excluded.apply_url,company=excluded.company,title=excluded.title,
                description=excluded.description,location=excluded.location,remote=excluded.remote,department=excluded.department,
                employment_type=excluded.employment_type,compensation=excluded.compensation,published_at=excluded.published_at,
                last_seen_at=excluded.last_seen_at,active=1,raw_json=excluded.raw_json,content_hash=excluded.content_hash
            "#, params![format!("job_{}", Uuid::new_v4()), tenant.id, external_id, job.canonical_url, job.apply_url,
                        job.company, job.title, job.description, job.location, job.remote.map(|v| if v { 1_i64 } else { 0_i64 }), job.department,
                        job.employment_type, job.compensation, job.published_at, now, serde_json::to_string(&job.raw)?, hash])?;
        }

        // A successful complete poll is authoritative for active membership.
        // Jobs omitted from this pass are marked inactive, but their workflow status/history is retained.
        let deactivated = if jobs.is_empty() {
            tx.execute("UPDATE jobs SET active=0 WHERE tenant_id=?1 AND active=1", [&tenant.id])?
        } else {
            let placeholders = (0..seen.len()).map(|i| format!("?{}", i + 2)).collect::<Vec<_>>().join(",");
            let sql = format!("UPDATE jobs SET active=0 WHERE tenant_id=?1 AND active=1 AND external_id NOT IN ({placeholders})");
            let mut values: Vec<rusqlite::types::Value> = vec![tenant.id.clone().into()];
            values.extend(seen.into_iter().map(Into::into));
            tx.execute(&sql, rusqlite::params_from_iter(values))?
        };
        tx.execute("UPDATE tenants SET active_job_count=?1,last_seen_at=?2 WHERE id=?3", params![jobs.len() as i64, now, tenant.id])?;
        if changed > 0 || deactivated > 0 {
            tx.execute("INSERT INTO events(entity_kind,entity_id,event,payload_json,at) VALUES('tenant',?1,'jobs_replaced',?2,?3)",
                       params![tenant.id, serde_json::json!({"jobs": jobs.len(), "changed": changed, "deactivated": deactivated}).to_string(), now])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn mark_scan_success(&self, tenant_id: &str, jobs: usize, interval: std::time::Duration) -> Result<()> {
        let conn = self.connection()?;
        let now = Utc::now();
        let next = now + ChronoDuration::from_std(interval).unwrap_or_else(|_| ChronoDuration::minutes(30));
        conn.execute(r#"UPDATE tenants SET last_scanned_at=?1,next_scan_at=?2,active_job_count=?3,failure_streak=0,blocked_until=NULL,last_error=NULL WHERE id=?4"#,
                     params![ts(now), ts(next), jobs as i64, tenant_id])?;
        self.event_conn(&conn, "tenant", tenant_id, "scan_succeeded", Some(serde_json::json!({"jobs":jobs})))
    }

    pub fn mark_scan_failure(&self, tenant_id: &str, error: &str) -> Result<()> {
        let conn = self.connection()?;
        let now = Utc::now();
        let streak: i64 = conn.query_row("SELECT failure_streak FROM tenants WHERE id=?1", [tenant_id], |r| r.get(0)).optional()?.unwrap_or(0) + 1;
        let minutes = (5_i64 * 2_i64.pow((streak.saturating_sub(1).min(8)) as u32)).min(24 * 60);
        let blocked = now + ChronoDuration::minutes(minutes);
        conn.execute("UPDATE tenants SET last_scanned_at=?1,next_scan_at=?2,failure_streak=?3,blocked_until=?2,last_error=?4 WHERE id=?5",
                     params![ts(now), ts(blocked), streak, truncate(error, 4000), tenant_id])?;
        self.event_conn(&conn, "tenant", tenant_id, "scan_failed", Some(serde_json::json!({"error": truncate(error,1000),"failure_streak":streak})))
    }

    pub fn list_jobs(&self, q: &JobQuery) -> Result<Vec<Job>> {
        let conn = self.connection()?;
        let mut sql = String::from(r#"
          SELECT j.*,t.ats AS tenant_ats,t.tenant_key AS tenant_key
          FROM jobs j JOIN tenants t ON t.id=j.tenant_id WHERE 1=1
        "#);
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(ref tenant) = q.tenant {
            if let Some((ats, key)) = tenant.split_once(':') {
                // Canonical `ats:key` reference (also accept a bare tenant UUID/key).
                sql.push_str(&format!(" AND (j.tenant_id=?{} OR (t.ats=?{} AND t.tenant_key=?{}))", values.len()+1, values.len()+2, values.len()+3));
                values.push(tenant.clone().into()); values.push(ats.to_string().into()); values.push(key.to_string().into());
            } else {
                sql.push_str(&format!(" AND (j.tenant_id=?{} OR t.tenant_key=?{})", values.len()+1, values.len()+1));
                values.push(tenant.clone().into());
            }
        }
        if let Some(status) = q.status { sql.push_str(&format!(" AND j.status=?{}", values.len()+1)); values.push(status.as_str().to_string().into()); }
        if let Some(active) = q.active { sql.push_str(&format!(" AND j.active=?{}", values.len()+1)); values.push((if active {1_i64}else{0_i64}).into()); }
        if let Some(ref text) = q.text {
            sql.push_str(&format!(" AND (j.title LIKE ?{} OR j.company LIKE ?{} OR j.description LIKE ?{})", values.len()+1, values.len()+1, values.len()+1));
            values.push(format!("%{text}%").into());
        }
        if let Some(ref url) = q.url {
            sql.push_str(&format!(" AND (j.canonical_url=?{} OR j.apply_url=?{})", values.len()+1, values.len()+1));
            values.push(url.clone().into()); values.push(url.clone().into());
        }
        // Keyset cursor pagination: seek with an index instead of OFFSET scanning.
        // Cursor is exclusive on (last_seen_at DESC, id DESC); always used when both parts are set.
        if let (Some(last_seen_at), Some(id)) = (&q.before_last_seen_at, &q.before_id) {
            // SQLite stores UTC timestamps with "+00:00", but JSON RPC's
            // DateTime serializer emits "Z". Normalize to the storage format
            // before lexical comparison, or all rows sharing the cursor time
            // incorrectly precede the "Z" boundary and repeat on later pages.
            let stored_cursor = ts(parsed(last_seen_at.clone()).context("invalid last_seen_at cursor")?);
            sql.push_str(&format!(" AND (j.last_seen_at < ?{} OR (j.last_seen_at = ?{} AND j.id < ?{}))", values.len()+1, values.len()+2, values.len()+3));
            values.push(stored_cursor.clone().into());
            values.push(stored_cursor.into());
            values.push(id.clone().into());
        }
        sql.push_str(&format!(" ORDER BY j.last_seen_at DESC, j.id DESC LIMIT ?{} OFFSET ?{}", values.len()+1, values.len()+2));
        values.push((q.limit.max(1).min(100_000) as i64).into());
        values.push((q.offset as i64).into());
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), job_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_job(&self, id: &str) -> Result<Option<Job>> {
        let conn = self.connection()?;
        Ok(conn.query_row(r#"SELECT j.*,t.ats AS tenant_ats,t.tenant_key AS tenant_key FROM jobs j JOIN tenants t ON t.id=j.tenant_id WHERE j.id=?1 OR j.canonical_url=?1"#,
                          [id], job_from_row).optional()?)
    }

    pub fn set_job_status(&self, ids: &[String], status: JobStatus) -> Result<(usize, Vec<String>)> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let now = ts(Utc::now());
        let mut changed = 0usize;
        let mut missing = Vec::new();
        for reference in ids {
            let Some(id) = resolve_job_id(&tx, reference)? else { missing.push(reference.clone()); continue; };
            let n = tx.execute("UPDATE jobs SET status=?1 WHERE id=?2", params![status.as_str(), id])?;
            changed += n;
            if n > 0 {
                tx.execute("INSERT INTO events(entity_kind,entity_id,event,payload_json,at) VALUES('job',?1,?2,NULL,?3)", params![id, format!("status.{}", status.as_str()), now])?;
            }
        }
        tx.commit()?;
        Ok((changed, missing))
    }

    pub fn tag_jobs(&self, ids: &[String], add: &[String], remove: &[String]) -> Result<usize> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let mut changed = 0;
        for reference in ids {
            let Some(id) = resolve_job_id(&tx, reference)? else { continue; };
            let raw: Option<String> = tx.query_row("SELECT tags_json FROM jobs WHERE id=?1", [&id], |r| r.get(0)).optional()?;
            let Some(raw) = raw else { continue; };
            let mut tags: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            tags.retain(|t| !remove.iter().any(|r| r.eq_ignore_ascii_case(t)));
            for tag in add { if !tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) { tags.push(tag.clone()); } }
            tags.sort();
            tx.execute("UPDATE jobs SET tags_json=?1 WHERE id=?2", params![serde_json::to_string(&tags)?, id])?;
            changed += 1;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn set_job_note(&self, reference: &str, note: Option<&str>) -> Result<bool> {
        let conn = self.connection()?;
        let Some(id) = resolve_job_id(&conn, reference)? else { return Ok(false); };
        Ok(conn.execute("UPDATE jobs SET notes=?1 WHERE id=?2", params![note, id])? > 0)
    }

    pub fn stats(&self) -> Result<CorpusStats> {
        let conn = self.connection()?;
        let scalar = |sql: &str| -> Result<i64> { Ok(conn.query_row(sql, [], |r| r.get(0))?) };
        Ok(CorpusStats {
            tenants_total: scalar("SELECT count(*) FROM tenants")?,
            tenants_active: scalar("SELECT count(*) FROM tenants WHERE active=1")?,
            jobs_total: scalar("SELECT count(*) FROM jobs")?,
            jobs_active: scalar("SELECT count(*) FROM jobs WHERE active=1")?,
            jobs_new: scalar("SELECT count(*) FROM jobs WHERE active=1 AND status='new'")?,
            jobs_accepted: scalar("SELECT count(*) FROM jobs WHERE status='accepted'")?,
            jobs_submitted: scalar("SELECT count(*) FROM jobs WHERE status='submitted'")?,
        })
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.connection()?;
        Ok(conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.connection()?;
        conn.execute("INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
                     params![key, value, ts(Utc::now())])?;
        Ok(())
    }

    pub fn host_blocked_until(&self, host: &str) -> Result<Option<DateTime<Utc>>> {
        let conn = self.connection()?;
        let raw: Option<String> = conn.query_row("SELECT blocked_until FROM host_state WHERE host=?1", [host], |r| r.get(0)).optional()?.flatten();
        Ok(raw.as_deref().and_then(parse_ts))
    }

    pub fn record_host_success(&self, host: &str, status: u16) -> Result<()> {
        let conn = self.connection()?;
        let now = ts(Utc::now());
        conn.execute(r#"INSERT INTO host_state(host,failure_streak,blocked_until,last_status,last_error,updated_at) VALUES(?1,0,NULL,?2,NULL,?3)
          ON CONFLICT(host) DO UPDATE SET failure_streak=0,blocked_until=NULL,last_status=excluded.last_status,last_error=NULL,updated_at=excluded.updated_at"#,
          params![host, status as i64, now])?;
        Ok(())
    }

    pub fn record_host_failure(&self, host: &str, status: Option<u16>, error: &str, retry_after: Option<std::time::Duration>) -> Result<()> {
        let conn = self.connection()?;
        let old: i64 = conn.query_row("SELECT failure_streak FROM host_state WHERE host=?1", [host], |r| r.get(0)).optional()?.unwrap_or(0);
        let streak = old + 1;
        let fallback = std::time::Duration::from_secs((30_u64 * 2_u64.pow((streak.saturating_sub(1).min(8)) as u32)).min(6 * 3600));
        let delay = retry_after.unwrap_or(fallback);
        let until = Utc::now() + ChronoDuration::from_std(delay).unwrap_or_else(|_| ChronoDuration::minutes(5));
        conn.execute(r#"INSERT INTO host_state(host,failure_streak,blocked_until,last_status,last_error,updated_at) VALUES(?1,?2,?3,?4,?5,?6)
          ON CONFLICT(host) DO UPDATE SET failure_streak=excluded.failure_streak,blocked_until=excluded.blocked_until,last_status=excluded.last_status,last_error=excluded.last_error,updated_at=excluded.updated_at"#,
          params![host, streak, ts(until), status.map(i64::from), truncate(error, 2000), ts(Utc::now())])?;
        Ok(())
    }

    pub fn events(&self, limit: usize) -> Result<Vec<serde_json::Value>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare("SELECT seq,entity_kind,entity_id,event,payload_json,at FROM events ORDER BY seq DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit.min(10_000) as i64], |r| {
            let payload: Option<String> = r.get(4)?;
            Ok(serde_json::json!({
                "seq": r.get::<_,i64>(0)?, "entity_kind": r.get::<_,String>(1)?, "entity_id": r.get::<_,String>(2)?,
                "event": r.get::<_,String>(3)?, "payload": payload.and_then(|p| serde_json::from_str::<serde_json::Value>(&p).ok()), "at": r.get::<_,String>(5)?
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn event_conn(&self, conn: &Connection, kind: &str, id: &str, event: &str, payload: Option<serde_json::Value>) -> Result<()> {
        conn.execute("INSERT INTO events(entity_kind,entity_id,event,payload_json,at) VALUES(?1,?2,?3,?4,?5)",
                     params![kind,id,event,payload.map(|p| p.to_string()),ts(Utc::now())])?;
        Ok(())
    }
}

fn tenant_from_row(row: &Row<'_>) -> rusqlite::Result<Tenant> {
    let ats: String = row.get("ats")?;
    let mode: String = row.get("fetch_mode")?;
    Ok(Tenant {
        id: row.get("id")?, ats: ats.parse().map_err(conv_err)?, tenant_key: row.get("tenant_key")?, careers_url: row.get("careers_url")?,
        company_domain: row.get("company_domain")?, company_name: row.get("company_name")?, discovered_from: row.get("discovered_from")?,
        fetch_mode: mode.parse().map_err(conv_err)?, first_seen_at: parsed(row.get("first_seen_at")?).map_err(conv_err)?,
        last_seen_at: parsed(row.get("last_seen_at")?).map_err(conv_err)?, last_scanned_at: opt_dt(row, "last_scanned_at")?,
        next_scan_at: opt_dt(row, "next_scan_at")?, active_job_count: row.get("active_job_count")?, active: row.get::<_,i64>("active")? != 0,
        failure_streak: row.get("failure_streak")?, blocked_until: opt_dt(row, "blocked_until")?, last_error: row.get("last_error")?,
        metadata: serde_json::from_str(&row.get::<_,String>("metadata_json")?).unwrap_or_else(|_| serde_json::json!({})),
    })
}

fn job_from_row(row: &Row<'_>) -> rusqlite::Result<Job> {
    let ats: String = row.get("tenant_ats")?;
    let status: String = row.get("status")?;
    let remote: Option<i64> = row.get("remote")?;
    Ok(Job {
        id: row.get("id")?, tenant_id: row.get("tenant_id")?, ats: ats.parse().map_err(conv_err)?, tenant_key: row.get("tenant_key")?,
        external_id: row.get("external_id")?, canonical_url: row.get("canonical_url")?, apply_url: row.get("apply_url")?, company: row.get("company")?,
        title: row.get("title")?, description: row.get("description")?, location: row.get("location")?, remote: remote.map(|v| v != 0),
        department: row.get("department")?, employment_type: row.get("employment_type")?, compensation: row.get("compensation")?, published_at: row.get("published_at")?,
        first_seen_at: parsed(row.get("first_seen_at")?).map_err(conv_err)?, last_seen_at: parsed(row.get("last_seen_at")?).map_err(conv_err)?,
        active: row.get::<_,i64>("active")? != 0, status: status.parse().map_err(conv_err)?,
        tags: serde_json::from_str(&row.get::<_,String>("tags_json")?).unwrap_or_default(), notes: row.get("notes")?,
        raw: serde_json::from_str(&row.get::<_,String>("raw_json")?).unwrap_or(serde_json::Value::Null), content_hash: row.get("content_hash")?,
    })
}

fn opt_dt(row: &Row<'_>, name: &str) -> rusqlite::Result<Option<DateTime<Utc>>> {
    let raw: Option<String> = row.get(name)?;
    raw.map(|s| parsed(s).map_err(conv_err)).transpose()
}
fn conv_err(e: anyhow::Error) -> rusqlite::Error { rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))) }
fn ts(dt: DateTime<Utc>) -> String { dt.to_rfc3339() }
fn parsed(s: String) -> Result<DateTime<Utc>> { Ok(DateTime::parse_from_rfc3339(&s)?.with_timezone(&Utc)) }
fn parse_ts(s: &str) -> Option<DateTime<Utc>> { DateTime::parse_from_rfc3339(s).ok().map(|v| v.with_timezone(&Utc)) }
fn truncate(s: &str, max: usize) -> String { s.chars().take(max).collect() }
fn short_hash(s: &str) -> String { let d = Sha256::digest(s.as_bytes()); format!("url_{}", &hex_bytes(&d)[..24]) }
fn resolve_job_id(conn: &rusqlite::Connection, reference: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT id FROM jobs WHERE id=?1 OR canonical_url=?2 OR apply_url=?3", params![reference, reference, reference], |r| r.get(0)).optional()?)
}

fn job_hash(job: &JobDraft) -> Result<String> {
    let mut h = Sha256::new();
    h.update(job.title.as_bytes()); h.update([0]); h.update(job.description.as_bytes()); h.update([0]);
    h.update(job.location.as_deref().unwrap_or("").as_bytes()); h.update([0]); h.update(job.compensation.as_deref().unwrap_or("").as_bytes());
    Ok(hex_bytes(&h.finalize()))
}

fn hex_bytes(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
