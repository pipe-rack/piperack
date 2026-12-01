use std::collections::{HashMap, VecDeque};

use anyhow::{bail, Result};

use crate::process::ProcessSpec;

pub(super) struct Dependencies {
    pub(super) upstream: Vec<Vec<usize>>,
    pub(super) startup_order: Vec<usize>,
}

impl Dependencies {
    pub(super) fn new(specs: &[ProcessSpec]) -> Result<Self> {
        let names: HashMap<_, _> = specs
            .iter()
            .enumerate()
            .map(|(id, spec)| (spec.name.as_str(), id))
            .collect();
        let mut upstream = vec![Vec::new(); specs.len()];
        let mut downstream = vec![Vec::new(); specs.len()];

        for (id, spec) in specs.iter().enumerate() {
            for name in &spec.depends_on {
                let Some(&dependency) = names.get(name.as_str()) else {
                    bail!(
                        "process {:?} depends on unknown process {:?}",
                        spec.name,
                        name
                    );
                };
                if !upstream[id].contains(&dependency) {
                    upstream[id].push(dependency);
                    downstream[dependency].push(id);
                }
            }
        }

        let mut remaining: Vec<_> = upstream.iter().map(Vec::len).collect();
        let mut ready: VecDeque<_> = (0..specs.len()).filter(|&id| remaining[id] == 0).collect();
        let mut startup_order = Vec::with_capacity(specs.len());
        while let Some(id) = ready.pop_front() {
            startup_order.push(id);
            for &dependent in &downstream[id] {
                remaining[dependent] -= 1;
                if remaining[dependent] == 0 {
                    ready.push_back(dependent);
                }
            }
        }

        if startup_order.len() != specs.len() {
            let mut path = Vec::new();
            let mut id = remaining.iter().position(|&count| count > 0).unwrap();
            while !path.contains(&id) {
                path.push(id);
                id = *upstream[id]
                    .iter()
                    .find(|&&dep| remaining[dep] > 0)
                    .unwrap();
            }
            let cycle = path
                .iter()
                .copied()
                .skip_while(|&node| node != id)
                .chain(std::iter::once(id))
                .map(|node| specs[node].name.as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
            bail!("dependency cycle: {cycle}");
        }

        Ok(Self {
            upstream,
            startup_order,
        })
    }
}
