//! 目标要知道的别处的事：花了多少钱、几点了、后台有什么在跑。

use crate::{models::Catalog, session};
use ahx_core::ReplyUsage;
use ahx_crew::{Crew, Progress};
use ahx_goal::{Running, Surroundings};
use ahx_tools::jobs::{Job, Jobs};
use ahx_view::question::Questions;
use std::{sync::Arc, time::Duration};

pub(crate) struct Around {
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) questions: Questions,
    pub(crate) crew: Crew,
    pub(crate) jobs: Jobs,
}

impl Surroundings for Around {
    fn price(&self, reply: &ReplyUsage) -> Option<f64> {
        let (provider, model) = (reply.provider.as_ref()?, reply.model.as_ref()?);
        self.catalog.price(provider, model, &reply.usage)
    }

    fn local_time(&self, unix_ms: u64) -> String {
        session::local_time(unix_ms, "[year]-[month]-[day] [hour]:[minute]")
    }

    fn running(&self) -> Vec<Running> {
        let command = |job: Job| Running {
            label: job.label,
            kind: "bash".into(),
            time: Some(job.started.elapsed()),
        };
        let subagent = |member: Progress| Running {
            label: member.label,
            kind: format!("{} subagent", member.role),
            time: member.started.map(|started| started.elapsed()),
        };
        // 正在停的，结果已经没有人在等。
        let commands = self.jobs.list().into_iter().filter(|job| !job.stopping);
        let subagents = self.crew.awaited().into_iter();
        commands
            .map(command)
            .chain(subagents.map(subagent))
            .collect()
    }

    fn waited(&self) -> Duration {
        self.questions.waited()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Settings, models::Tuning};
    use ahx_core::Usage;

    #[test]
    fn a_reply_costs_what_its_model_is_priced_at() {
        let settings: Settings = serde_json::from_str(
            r#"{"providers": {"p": {"models": {
                "big": {"model": "big-1", "cost": {"input": 5, "output": 30, "cacheRead": 0.5}}
            }}}}"#,
        )
        .unwrap();
        let around = Around {
            catalog: Arc::new(Catalog::new(settings, Tuning::default())),
            questions: Questions::default(),
            crew: Crew::default(),
            jobs: Jobs::default(),
        };
        let reply = |model: Option<&str>| ReplyUsage {
            provider: Some("p".into()),
            model: model.map(str::to_owned),
            usage: Usage {
                input: 100_000,
                output: 10_000,
                cache_read: 1_000_000,
                ..Usage::default()
            },
        };
        let price = around.price(&reply(Some("big-1"))).unwrap();
        assert!((price - 1.3).abs() < 1e-9, "{price}");
        assert_eq!(around.price(&reply(Some("other"))), None);
        assert_eq!(around.price(&reply(None)), None);
    }

    #[test]
    fn the_local_time_is_given_to_the_minute() {
        let around = Around {
            catalog: Arc::default(),
            questions: Questions::default(),
            crew: Crew::default(),
            jobs: Jobs::default(),
        };
        let now = ahx_core::now_unix_ms();
        let (now, day_ago) = (around.local_time(now), around.local_time(now - 86_400_000));
        assert_eq!(now.len(), "2026-12-24 03:12".len(), "{now}");
        assert_ne!(now[..10], day_ago[..10]);
        assert_eq!(now[10..], day_ago[10..]);
    }
}
