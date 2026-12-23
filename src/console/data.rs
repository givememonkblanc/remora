use super::{HISTORY_LIMIT, Record, now};
use crate::App;
use futures_util::future::join_all;
use uuid::Uuid;

pub const POINTS: usize = 48;

#[derive(Default, Clone, Copy)]
pub struct Stats {
    pub count: u64,
    pub ok: u64,
    pub ms: u64,
    pub tokens: u64,
    pub reported: u64,
    pub cost: f64,
    pub priced: u64,
    pub local: u64,
    pub fallbacks: u64,
}
impl Stats {
    fn add(&mut self, b: Self) {
        self.count += b.count;
        self.ok += b.ok;
        self.ms += b.ms;
        self.reported += b.reported;
        self.tokens = self.tokens.saturating_add(b.tokens);
        self.cost += b.cost;
        self.priced += b.priced;
        self.local += b.local;
        self.fallbacks += b.fallbacks;
    }
    pub fn success(&self) -> f64 {
        100. * self.ok as f64 / self.count.max(1) as f64
    }
    pub fn latency(&self) -> f64 {
        self.ms as f64 / self.count.max(1) as f64
    }
}

pub struct Model {
    pub id: String,
    pub title: String,
    pub description: String,
    pub window: Option<u64>,
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub tools: bool,
    pub streaming: bool,
    pub traffic: [u64; 24],
    pub provider: String,
    pub region: Option<String>,
    pub engine: String,
    pub local: bool,
    pub ready: bool,
    pub retry_after: Option<u64>,
    pub active: u64,
    pub parallel: u64,
    pub waiting: u64,
    pub stats: Stats,
}

pub struct Dashboard {
    pub at: u64,
    pub hours: u64,
    pub start: u64,
    pub models: Vec<Model>,
    pub aliases: Vec<(String, Vec<String>)>,
    pub series: [Stats; POINTS],
    pub total: Stats,
    pub prior: Stats,
    pub recent: Vec<Record>,
    pub truncated: bool,
    pub comparable: bool,
}

impl Dashboard {
    fn new(hours: u64, models: Vec<Model>, aliases: Vec<(String, Vec<String>)>) -> Self {
        let at = now();
        Self {
            at,
            hours,
            start: at.saturating_sub(hours * 3600),
            models,
            aliases,
            series: [Stats::default(); POINTS],
            total: Stats::default(),
            prior: Stats::default(),
            recent: vec![],
            truncated: false,
            comparable: false,
        }
    }
    fn add(&mut self, index: usize, point: usize, stats: Stats) {
        self.models[index].stats.add(stats);
        self.models[index].traffic[point / 2] =
            self.models[index].traffic[point / 2].saturating_add(stats.tokens);
        self.series[point].add(stats);
        self.total.add(stats);
    }
    pub async fn live(app: &App, hours: u64, probe: bool) -> Self {
        let cat = app.catalog();
        let routes: Vec<_> = cat
            .routes
            .iter()
            .filter(|r| (!app.local_only || r.model.local()) && app.region_allowed(&r.model, None))
            .collect();
        let mut indexes = vec![None; cat.routes.len()];
        for (index, route) in routes.iter().enumerate() {
            indexes[route.index] = Some(index);
        }
        let models = join_all(routes.iter().map(|r| async {
            let state = if probe {
                r.status(&app.client).await
            } else {
                serde_json::Value::Null
            };
            let model = &r.model;
            Model {
                id: model.id.clone(),
                title: model.id.clone(),
                description: String::new(),
                window: model.context_window.or_else(|| {
                    model
                        .gguf
                        .as_ref()
                        .map(|_| model.context.unwrap_or(4096) as u64)
                }),
                input: model.input_micro_usd,
                output: model.output_micro_usd,
                tools: model.supports_tools(),
                streaming: model.streaming.unwrap_or(true),
                traffic: [0; 24],
                provider: model.provider_id().to_owned(),
                region: model.region.clone(),
                engine: model.engine().to_owned(),
                local: model.local(),
                ready: state["ready"] == true,
                retry_after: state["retryAfterSeconds"].as_u64(),
                active: state["active"].as_u64().unwrap_or(0),
                parallel: model.parallel as u64,
                waiting: state["waiting"].as_u64().unwrap_or(0),
                stats: Stats::default(),
            }
        }))
        .await;
        let aliases = cat
            .aliases
            .iter()
            .filter_map(|(name, ids)| {
                let visible: Vec<_> = ids
                    .iter()
                    .filter_map(|&i| indexes[i].map(|index| models[index].id.clone()))
                    .collect();
                (!visible.is_empty()).then(|| (name.clone(), visible))
            })
            .collect();
        let mut d = Self::new(hours, models, aliases);
        let previous = d.start.saturating_sub(hours * 3600);
        let rows = app.console.history.lock().unwrap();
        d.truncated = rows.len() == HISTORY_LIMIT && rows.front().is_some_and(|r| r.at >= d.start);
        d.comparable = app.console.started <= previous
            && (rows.len() < HISTORY_LIMIT || rows.front().is_some_and(|r| r.at <= previous));
        for row in rows.iter().rev() {
            let Some(model) = indexes[row.model] else {
                continue;
            };
            if row.at < previous {
                continue;
            }
            let values = Stats {
                count: 1,
                ok: row.success as u64,
                ms: row.ms,
                tokens: row.tokens.unwrap_or(0),
                reported: row.tokens.is_some() as u64,
                cost: row.cost.unwrap_or(0.),
                priced: row.cost.is_some() as u64,
                local: d.models[model].local as u64,
                fallbacks: row.fallback as u64,
            };
            if row.at < d.start {
                d.prior.add(values);
                continue;
            }
            let point = ((row.at - d.start) * POINTS as u64 / (hours * 3600)) as usize;
            d.add(model, point.min(POINTS - 1), values);
            if d.recent.len() < 100 {
                d.recent.push(Record { model, ..*row });
            }
        }
        d
    }

    pub fn demo(hours: u64) -> Self {
        // Synthetic catalog metadata, never merged into authenticated model data.
        let catalog = [
            (
                "openai/gpt-4o",
                128000,
                2.5,
                10.,
                "텍스트와 이미지를 함께 분석하고, 대화와 코드 작성, 도구 호출을 처리합니다.",
            ),
            (
                "anthropic/claude-3.5-sonnet",
                200000,
                3.,
                15.,
                "긴 문서를 읽고 복잡한 코드를 분석하는 작업에 적합한 모델입니다.",
            ),
            (
                "meta-llama/llama-3.1-70b",
                131072,
                0.,
                0.,
                "vLLM에서 실행하는 로컬 모델입니다. 내부 문서 요약과 다국어 질의응답에 사용할 수 있습니다.",
            ),
            (
                "google/gemini-2.0-flash",
                1048576,
                0.1,
                0.4,
                "긴 문맥을 처리하며 빠른 응답이 필요한 대화와 대량 분류 작업에 적합합니다.",
            ),
            (
                "qwen/qwen2.5-32b",
                32768,
                0.,
                0.,
                "Ollama에서 실행하는 로컬 모델입니다. 코드 생성과 구조화된 데이터 추출을 지원합니다.",
            ),
        ];
        let fixtures = [
            ("GPT-4o", "OpenAI", "OpenAI", false, 36, 721),
            ("Claude 3.5 Sonnet", "Anthropic", "OpenAI", false, 25, 893),
            ("Llama 3.1 70B", "Meta", "vLLM", true, 19, 413),
            ("Gemini 2.0 Flash", "Google", "OpenAI", false, 12, 392),
            ("Qwen2.5 32B", "Qwen", "Ollama", true, 8, 624),
        ];
        let models = fixtures
            .iter()
            .enumerate()
            .map(|(i, &(name, provider, engine, local, ..))| Model {
                id: catalog[i].0.into(),
                title: name.into(),
                description: catalog[i].4.into(),
                window: Some(catalog[i].1),
                input: Some(catalog[i].2),
                output: Some(catalog[i].3),
                tools: i != 4,
                streaming: true,
                traffic: [0; 24],
                provider: provider.into(),
                region: Some(["us", "us", "kr", "jp", "kr"][i].into()),
                engine: engine.into(),
                local,
                ready: true,
                retry_after: None,
                active: [4, 3, 2, 1, 1][i],
                parallel: [16, 12, 8, 8, 4][i],
                waiting: 0,
                stats: Stats::default(),
            })
            .collect();
        let aliases = vec![
            (
                "chat".into(),
                vec![catalog[0].0.into(), catalog[1].0.into()],
            ),
            (
                "local".into(),
                vec![catalog[2].0.into(), catalog[4].0.into()],
            ),
            (
                "fast".into(),
                vec![catalog[3].0.into(), catalog[0].0.into()],
            ),
        ];
        let mut d = Self::new(hours, models, aliases);
        let sample_cost = |i: usize, tokens: u64| {
            let output = tokens / 4;
            (tokens - output) as f64 * catalog[i].2 + output as f64 * catalog[i].3
        };
        let traffic = [
            28, 32, 30, 38, 33, 36, 42, 40, 52, 47, 60, 55, 58, 46, 42, 47, 37, 34, 29, 36, 34, 44,
            47, 61, 58, 66, 53, 57, 48, 46, 53, 61, 58, 71, 67, 80, 76, 65, 70, 59, 51, 58, 55, 63,
            71, 65, 72, 81,
        ];
        for (point, &volume) in traffic.iter().enumerate() {
            for (i, &(_, _, _, local, weight, latency)) in fixtures.iter().enumerate() {
                let noise = (point * 37 + i * 17 + hours as usize * 3) % 21;
                let count = (volume + (noise as u64)).saturating_mul(weight) * hours / 240;
                let failed = (count * (1 + (point as u64 * 7 + i as u64 * 3) % 9) + 500) / 1000;
                let stats = Stats {
                    count,
                    ok: count - failed,
                    ms: count * (latency + noise as u64 * 11),
                    tokens: count * (730 + noise as u64 * 30),
                    reported: count,
                    cost: sample_cost(i, count * (730 + noise as u64 * 30)),
                    priced: count,
                    local: if local { count } else { 0 },
                    fallbacks: count / 90,
                };
                d.add(i, point, stats);
            }
        }
        let prior = (d.total.count as f64 / 1.127) as u64;
        d.prior = Stats {
            count: prior,
            ok: prior * 992 / 1000,
            ms: prior * 839,
            priced: prior,
            cost: d.total.cost / 1.084,
            ..Default::default()
        };
        d.comparable = true;
        for n in 0..36 {
            let model = n % fixtures.len();
            let success = n % 13 != 7;
            d.recent.push(Record {
                at: d.at - 4 - n as u64 * 13,
                trace: Uuid::from_u128((n as u128 + 5) * 0x1752ad1941824af683cb784255785a2),
                model,
                http: if success { 200 } else { 503 },
                success,
                ms: fixtures[model].5 + (n as u64 * 23) % 430,
                tokens: success.then_some(875 + (n as u64 * 71) % 1650),
                cost: success.then_some(sample_cost(model, 875 + (n as u64 * 71) % 1650)),
                fallback: n % 11 == 4,
            });
        }
        d
    }
}
