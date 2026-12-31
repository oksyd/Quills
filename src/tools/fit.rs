use super::*;
use crate::engine::{
    decoder::{Decoder, Kind},
    fluency::*,
};
pub(super) fn run(source: &Path) -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut lines = Vec::new();
    build_data(source, root.path(), Some(&mut lines))?;
    let config = Config {
        learning: false,
        ..Config::default()
    };
    let res = Resources::load(root.path(), &config)?;
    let snap = Snapshot::new(config, Some(res));
    let mut data = vec![];
    std::thread::scope(|scope| {
        let jobs = lines
            .chunks(lines.len().div_ceil(8).max(1))
            .map(|batch| {
                let snapshot = &snap;
                scope.spawn(move || examples(snapshot, batch))
            })
            .collect::<Vec<_>>();
        for job in jobs {
            data.extend(job.join().unwrap())
        }
    });
    println!("examples {} of {}", data.len(), lines.len());
    ensure!(!data.is_empty(), "no training examples");
    let params = fit(&data);
    println!("{params:?}");
    Ok(())
}
fn examples(snap: &Snapshot, batch: &[(String, String)]) -> Vec<Vec<Features>> {
    let mut groups = vec![];
    let model = &snap.resources.as_ref().unwrap().model;
    for (text, keys) in batch {
        let candidates = Decoder::training_paths(keys, snap);
        let Some(positive) = candidates
            .iter()
            .find(|p| p.text == *text && p.kind == Kind::Exact)
        else {
            continue;
        };
        let cache = Evidence::new(model);
        let baseline = features(&cache, positive, None);
        let mut group = vec![];
        for c in &candidates {
            if c.kind != Kind::Exact || c.text == *text || !c.text.chars().all(is_han) {
                continue;
            }
            let negative = features(&cache, c, None);
            group.push(std::array::from_fn(|j| negative[j] - baseline[j]));
            // Train against the strongest alternatives. Almost identical
            // low-scoring tails otherwise dominate long training sentences.
            if group.len() == 32 {
                break;
            }
        }
        if !group.is_empty() {
            groups.push(group)
        }
    }
    groups
}
fn fit(groups: &[Vec<Features>]) -> Features {
    let mut w = [0.; DIM];
    let mut m = [0.; DIM];
    let mut v = [0.; DIM];
    let mut probs = Vec::new();
    for epoch in 1..=350 {
        let mut gradient = [0.; DIM];
        let mut loss = 0.;
        for group in groups {
            probs.clear();
            let mut sum = 1.;
            for row in group {
                let p = dot(row, &w).min(70.).exp();
                probs.push(p);
                sum += p;
            }
            loss += sum.ln();
            for (row, p) in group.iter().zip(&probs) {
                for (d, &x) in gradient.iter_mut().zip(row) {
                    *d += x * (p / sum);
                }
            }
        }
        let rate = 0.04 * (1. - 0.85 * epoch as f32 / 350.);
        for j in 0..DIM {
            let g = gradient[j] / groups.len() as f32 + 0.001 * w[j];
            m[j] = 0.9 * m[j] + 0.1 * g;
            v[j] = 0.99 * v[j] + 0.01 * g * g;
            w[j] -= rate * m[j] / (v[j].sqrt() + 1e-7);
        }
        if epoch % 100 == 0 {
            println!("{epoch} loss {}", loss / groups.len() as f32);
        }
    }
    w
}

#[cfg(test)]
#[test]
fn conditional_fit_is_repeatable_and_favors_the_reference() {
    let mut alternative = [0.; DIM];
    alternative[1] = -2.;
    alternative[3] = 1.;
    let samples = [vec![alternative]];
    let solution = fit(&samples);
    assert_eq!(fit(&samples), solution);
    assert!(dot(&alternative, &solution) < 0.);
    assert!(solution.iter().all(|v| v.is_finite()));
}
