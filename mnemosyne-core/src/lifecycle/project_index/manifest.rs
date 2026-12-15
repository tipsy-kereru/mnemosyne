//! v4 project digests. Sorted paths make the root independent of edit order and history.
use super::*;

const PAGE: usize = 32;
type Hash = [u8; 32];

pub(super) struct ManifestTree {
    // Only the first key of each page is duplicated. Node 1 is the root.
    first: BTreeMap<String, usize>,
    nodes: Vec<Hash>,
}

fn leaf<'a>(entries: impl Iterator<Item = (&'a String, &'a String)>) -> WriteResult<Hash> {
    let mut digest = Sha256::new();
    digest.update([0]);
    for entry in entries.take(PAGE) {
        serde_json::to_writer(&mut digest, &entry).map_err(|e| invalid(e.to_string()))?;
    }
    Ok(digest.finalize().into())
}

impl ManifestTree {
    fn merge(&mut self, index: usize) {
        self.nodes[index] = Sha256::new()
            .chain_update([1])
            .chain_update(self.nodes[index * 2])
            .chain_update(self.nodes[index * 2 + 1])
            .finalize()
            .into();
    }

    fn build(manifest: &Manifest) -> WriteResult<Self> {
        let width = manifest.hashes.len().div_ceil(PAGE).next_power_of_two();
        let mut tree = Self {
            first: BTreeMap::new(),
            nodes: vec![[0; 32]; 2 * width],
        };
        let mut entries = manifest.hashes.iter().peekable();
        while let Some(&(path, _)) = entries.peek() {
            let index = width + tree.first.len();
            tree.first.insert(path.clone(), index);
            tree.nodes[index] = leaf(&mut entries)?;
        }
        for index in (1..width).rev() {
            tree.merge(index);
        }
        Ok(tree)
    }

    // Existing keys only, in path order. Recompute each touched page once.
    fn update<'a>(
        &mut self,
        manifest: &Manifest,
        paths: impl Iterator<Item = &'a String>,
    ) -> WriteResult<usize> {
        let mut previous = 0;
        let mut hashed = 0;
        let width = self.nodes.len() / 2;
        for path in paths {
            let (first, &index) = self.first.range::<String, _>(..=path).next_back().unwrap();
            if index == previous {
                continue;
            }
            previous = index;
            self.nodes[index] = leaf(manifest.hashes.range::<String, _>(first..))?;
            hashed += PAGE.min(manifest.hashes.len() - (index - width) * PAGE);
            let mut parent = index / 2;
            while parent > 0 {
                self.merge(parent);
                parent /= 2;
            }
        }
        Ok(hashed)
    }

    fn digest(&self, manifest: &Manifest) -> WriteResult<String> {
        let mut digest = Sha256::new();
        digest.update([2]);
        digest.update((manifest.hashes.len() as u64).to_be_bytes());
        digest.update(self.nodes[1]);
        serde_json::to_writer(&mut digest, &manifest.go_module)
            .map_err(|e| invalid(e.to_string()))?;
        Ok(format!("{:x}", digest.finalize()))
    }
}

impl Checkpoint {
    pub(super) fn project_hash(
        &mut self,
        edits: Option<&[FileEdit]>,
    ) -> WriteResult<(String, usize)> {
        if let (Some(tree), Some(edits)) = (&mut self.tree, edits) {
            let count = tree.update(&self.manifest, edits.iter().map(|edit| &edit.path))?;
            return Ok((tree.digest(&self.manifest)?, count));
        }
        let tree = ManifestTree::build(&self.manifest)?;
        let hash = tree.digest(&self.manifest)?;
        self.tree = Some(tree);
        Ok((hash, self.manifest.hashes.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_share_pages_and_match_a_cold_rebuild() {
        let mut manifest = Manifest::default();
        for i in 0..99 {
            let key = format!("한 글/\"{i:03}\\.py");
            manifest.hashes.insert(key.clone(), sha256(&key));
        }
        let mut tree = ManifestTree::build(&manifest).unwrap();
        let original = tree.digest(&manifest).unwrap();
        let paths: Vec<_> = manifest.hashes.keys().cloned().collect();
        for (indices, expected) in [(vec![0, 31, 32, 98], 67), (vec![96, 97], 3), (vec![64], 32)] {
            for &i in &indices {
                manifest.hashes.insert(paths[i].clone(), sha256("changed"));
            }
            assert_eq!(
                tree.update(&manifest, indices.iter().map(|&i| &paths[i]))
                    .unwrap(),
                expected
            );
            assert_ne!(tree.digest(&manifest).unwrap(), original);
            assert_eq!(
                tree.digest(&manifest).unwrap(),
                ManifestTree::build(&manifest)
                    .unwrap()
                    .digest(&manifest)
                    .unwrap()
            );
        }
        let previous = tree.digest(&manifest).unwrap();
        manifest.go_module = Some("example.org/demo".into());
        assert_ne!(tree.digest(&manifest).unwrap(), previous);
    }
}
