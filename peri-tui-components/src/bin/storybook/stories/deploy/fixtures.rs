//! Deterministic sample data adapted from vercel-labs/tui's examples/components.ts (908ff8e).

use super::theme;
use ratatui::style::Style;
use ratatui::text::Span;

const PROJECTS: [(&str, &[&str]); 9] = [
    (
        "storefront",
        &[
            "fix/cart-total",
            "feat/search",
            "fix/locale",
            "feat/wishlist",
            "fix/images",
        ],
    ),
    (
        "docs",
        &["fix/typos", "feat/guides", "fix/sidebar", "feat/versions"],
    ),
    (
        "checkout",
        &[
            "fix/tax-rounding",
            "feat/wallets",
            "fix/retries",
            "feat/coupons",
            "fix/address",
        ],
    ),
    ("search", &["feat/synonyms", "fix/ranking", "feat/filters"]),
    (
        "billing",
        &[
            "fix/invoices",
            "feat/receipts",
            "fix/proration",
            "feat/usage",
        ],
    ),
    (
        "dashboard",
        &["feat/charts", "fix/date-range", "feat/export"],
    ),
    (
        "auth",
        &["fix/session-expiry", "feat/passkeys", "fix/redirect"],
    ),
    ("images", &["feat/avif", "fix/cache-headers", "feat/blur"]),
    ("status", &["feat/incidents", "fix/uptime-graph"]),
];
const SHARED: [&str; 5] = [
    "chore/deps",
    "feat/dark-mode",
    "fix/flaky-test",
    "feat/api-keys",
    "fix/timeouts",
];
const AGES: [&str; 9] = ["8s", "2m", "14m", "40m", "1h", "3h", "6h", "1d", "2d"];

pub(super) fn projects() -> [&'static str; PROJECTS.len()] {
    PROJECTS.map(|(name, _)| name)
}

pub(super) struct Deployment {
    pub id: String,
    pub branch: &'static str,
    pub age: &'static str,
    status: &'static str,
    project: usize,
    env: usize,
}

impl Deployment {
    pub fn badge(&self) -> Span<'static> {
        let styles = theme().semantic.status;
        let color = match self.status {
            "Building" => styles.warning,
            "Error" => styles.error,
            _ => styles.success,
        };
        Span::styled(format!("● {}", self.status), Style::new().fg(color))
    }
}

pub(super) struct Fixtures {
    builds: Vec<Deployment>,
    visible: Vec<usize>,
}

impl Fixtures {
    pub fn new() -> Self {
        let mut seed = 41u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        let mut builds = Vec::new();
        for (project, (_, own)) in PROJECTS.into_iter().enumerate() {
            for (env, names) in [vec!["main"; 10], [own, &SHARED].concat()]
                .into_iter()
                .enumerate()
            {
                for (index, branch) in names.into_iter().enumerate() {
                    let id = format!("{:07x}", next() >> 4);
                    let building = env == 1 && index == 0;
                    let status = if building {
                        "Building"
                    } else if next() % 5 == 3 {
                        "Error"
                    } else {
                        "Ready"
                    };
                    let age = index + usize::from(!building) + (next() % 2) as usize;
                    builds.push(Deployment {
                        project,
                        env,
                        id,
                        branch,
                        status,
                        age: AGES[age.min(AGES.len() - 1)],
                    });
                }
            }
        }
        Self {
            builds,
            visible: Vec::new(),
        }
    }

    pub fn filter(&mut self, project: usize, env: usize, query: &str) {
        let query = query.to_lowercase();
        self.visible.clear();
        for (index, build) in self.builds.iter().enumerate() {
            if build.project == project
                && build.env == env
                && (build.branch.contains(&query) || build.status.to_lowercase().contains(&query))
            {
                self.visible.push(index);
            }
        }
    }

    pub fn get(&self, index: usize) -> Option<&Deployment> {
        self.visible.get(index).map(|&index| &self.builds[index])
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn rows(&self, wide: bool) -> Vec<Vec<Span<'_>>> {
        self.visible
            .iter()
            .map(|&index| {
                let build = &self.builds[index];
                let branch = Span::raw(build.branch);
                if wide {
                    vec![
                        Span::raw(build.id.as_str()),
                        branch,
                        build.badge(),
                        Span::raw(build.age),
                    ]
                } else {
                    vec![branch, build.badge()]
                }
            })
            .collect()
    }
}
