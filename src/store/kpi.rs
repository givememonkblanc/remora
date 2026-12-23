use super::{Store, db};
use crate::rules::Check;
use serde::Serialize;

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Stats {
    pub hours: u64,
    pub requests: i64,
    pub completed: i64,
    pub successful: i64,
    pub fallbacks: i64,
    pub recovered: i64,
    pub charged: i64,
    pub missing_costs: i64,
    pub unmetered: i64,
    pub compared: i64,
    pub cheapest_picks: i64,
    pub audited: i64,
    pub breaches: i64,
    pub baseline_nano_usd: i64,
    pub actual_nano_usd: i64,
    pub cheapest_nano_usd: i64,
    pub revenue_nano_usd: i64,
    pub reported_cost_nano_usd: i64,
    pub reported_input_tokens: i64,
    pub reported_output_tokens: i64,
    pub attempts: i64,
    pub reviews: i64,
    pub success_pct: Option<f64>,
    pub recovery_pct: Option<f64>,
    pub savings_pct: Option<f64>,
    pub capture_pct: Option<f64>,
    pub margin_pct: Option<f64>,
    pub cheapest_pct: Option<f64>,
}

fn percent(value: i64, total: i64) -> Option<f64> {
    (total > 0).then(|| 100.0 * value as f64 / total as f64)
}

impl Store {
    pub(crate) fn kpis(&self, hours: u64) -> Check<Stats> {
        if !matches!(hours, 1 | 6 | 24) {
            return Err((400, "invalid_window"));
        }
        // Roll up all supplier calls before counting customer requests. Reviews can precede
        // either generation in the ledger. Use the request's original rule, even after rollback.
        let mut s=self.read(|conn|db(conn.query_row(
            "WITH usage AS (
              SELECT r.id, r.state, r.revenue, count(a.seq) calls,
                sum(a.route = json_extract(v.rules, '$.' || json_quote(r.customer) ||
                    '.models.' || json_quote(r.model) || '.arena.semanticJudge')) reviews,
                count(a.seq)-count(a.cost) missing, sum(a.cost) cost, sum(a.input) input, sum(a.output) output
              FROM requests r
              LEFT JOIN attempts a ON r.id=a.request
              LEFT JOIN versions v ON r.version=v.version
              WHERE r.created BETWEEN unixepoch()-? AND unixepoch()
              GROUP BY r.id
             )
             SELECT count(*),sum(state!='pending'),sum(state IN ('charged','unmetered')),
              sum(calls-coalesce(reviews,0)>1 AND state!='pending'),
              sum(calls-coalesce(reviews,0)>1 AND state IN ('charged','unmetered')),
              sum(state='charged'),sum(missing),
              sum(state='unmetered'),count(c.baseline),sum(c.cheapest=u.cost),count(c.margin_breach),sum(c.margin_breach),
              sum(c.baseline),sum(CASE WHEN c.baseline IS NOT NULL THEN u.cost END),sum(c.cheapest),
              sum(revenue),sum(cost),sum(input),sum(output),sum(calls),sum(reviews)
             FROM usage u LEFT JOIN comparisons c ON u.id=c.request",[hours*3600],|row|{
                let n=|i:usize| row.get::<_,Option<i64>>(i).map(Option::unwrap_or_default);
                Ok(Stats{hours,requests:n(0)?,completed:n(1)?,successful:n(2)?,fallbacks:n(3)?,recovered:n(4)?,
                    charged:n(5)?,missing_costs:n(6)?,unmetered:n(7)?,compared:n(8)?,cheapest_picks:n(9)?,
                    audited:n(10)?,breaches:n(11)?,baseline_nano_usd:n(12)?,actual_nano_usd:n(13)?,
                    cheapest_nano_usd:n(14)?,revenue_nano_usd:n(15)?,reported_cost_nano_usd:n(16)?,
                    reported_input_tokens:n(17)?,reported_output_tokens:n(18)?,attempts:n(19)?,reviews:n(20)?,..Default::default()})
            })))?;
        s.success_pct = percent(s.successful, s.completed);
        s.recovery_pct = percent(s.recovered, s.fallbacks);
        let saved = s.baseline_nano_usd - s.actual_nano_usd;
        s.savings_pct = percent(saved, s.baseline_nano_usd);
        s.capture_pct = percent(saved, s.baseline_nano_usd - s.cheapest_nano_usd);
        s.cheapest_pct = percent(s.cheapest_picks, s.compared);
        if s.missing_costs == 0 && s.completed == s.requests && s.unmetered == 0 {
            s.margin_pct = percent(
                s.revenue_nano_usd - s.reported_cost_nano_usd,
                s.revenue_nano_usd,
            );
        }
        Ok(s)
    }
}
