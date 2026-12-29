use crate::{ats::detect_tenant, db::Db};
use anyhow::Result;
use ccdl::prelude::{Ccdl, CrawlSelector, UrlQuery};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, str::FromStr};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommonCrawlReport {
    pub crawl_selector: String,
    pub captures_examined: usize,
    pub unique_tenants: usize,
    pub families: Vec<FamilyReport>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FamilyReport { pub family: String, pub captures: usize, pub tenants: usize, pub error: Option<String> }

#[derive(Clone, Copy)] enum Match { Host, Domain }
struct Family { name: &'static str, pattern: &'static str, kind: Match }
const FAMILIES: &[Family] = &[
    Family{name:"greenhouse",pattern:"boards.greenhouse.io",kind:Match::Host},
    Family{name:"greenhouse-job-boards",pattern:"job-boards.greenhouse.io",kind:Match::Host},
    Family{name:"lever",pattern:"jobs.lever.co",kind:Match::Host},
    Family{name:"lever-eu",pattern:"jobs.eu.lever.co",kind:Match::Host},
    Family{name:"ashby",pattern:"jobs.ashbyhq.com",kind:Match::Host},
    Family{name:"workable",pattern:"apply.workable.com",kind:Match::Host},
    Family{name:"smartrecruiters",pattern:"careers.smartrecruiters.com",kind:Match::Host},
    Family{name:"recruitee",pattern:"recruitee.com",kind:Match::Domain},
    Family{name:"personio",pattern:"jobs.personio.de",kind:Match::Domain},
    Family{name:"teamtailor",pattern:"teamtailor.com",kind:Match::Domain},
    Family{name:"workday",pattern:"myworkdayjobs.com",kind:Match::Domain},
    Family{name:"breezy",pattern:"breezy.hr",kind:Match::Domain},
    Family{name:"jazzhr",pattern:"applytojob.com",kind:Match::Domain},
    Family{name:"pinpoint",pattern:"pinpointhq.com",kind:Match::Domain},
    Family{name:"paylocity",pattern:"recruiting.paylocity.com",kind:Match::Host},
    Family{name:"applicantpro",pattern:"applicantpro.com",kind:Match::Domain},
    Family{name:"pageup",pattern:"careers.pageuppeople.com",kind:Match::Host},
    Family{name:"jobvite",pattern:"jobs.jobvite.com",kind:Match::Host},
    Family{name:"bamboohr",pattern:"bamboohr.com",kind:Match::Domain},
    Family{name:"neogov",pattern:"www.governmentjobs.com",kind:Match::Host},
];

pub async fn scan(db: &Db, selector: &str, limit_per_family: usize, bulk: bool, user_agent: &str, only: &[String]) -> Result<CommonCrawlReport> {
    let crawls = CrawlSelector::from_str(selector)?;
    let client = Ccdl::builder().user_agent(user_agent).max_rps(2).max_concurrency(4).build()?;
    let mut all = HashSet::new(); let mut reports=Vec::new(); let mut examined=0;
    for family in FAMILIES {
        if !only.is_empty() && !only.iter().any(|x| family.name.contains(x) || x == family.name) { continue; }
        let mut captures=0; let mut found=HashSet::new();
        let query = match family.kind { Match::Host=>UrlQuery::host(family.pattern), Match::Domain=>UrlQuery::domain(family.pattern) }
            .status(200).crawls(crawls.clone()).limit(limit_per_family.max(1));
        let stream = if bulk { client.bulk(query).await } else { client.search(query).await };
        match stream {
            Ok(mut stream) => {
                while let Some(item)=stream.next().await {
                    let capture=match item{Ok(v)=>v,Err(e)=>{reports.push(FamilyReport{family:family.name.into(),captures,tenants:found.len(),error:Some(e.to_string())});break}};
                    captures+=1; examined+=1;
                    if let Some(draft)=detect_tenant(&capture.url,format!("common-crawl:{selector}")) {
                        let key=format!("{}:{}",draft.ats,draft.tenant_key);
                        if found.insert(key.clone()) { db.upsert_tenant(&draft)?; all.insert(key); }
                    }
                    if captures>=limit_per_family { break; }
                }
                if !reports.iter().any(|r|r.family==family.name) { reports.push(FamilyReport{family:family.name.into(),captures,tenants:found.len(),error:None}); }
            }
            Err(e)=>reports.push(FamilyReport{family:family.name.into(),captures:0,tenants:0,error:Some(e.to_string())}),
        }
    }
    Ok(CommonCrawlReport{crawl_selector:selector.into(),captures_examined:examined,unique_tenants:all.len(),families:reports})
}
