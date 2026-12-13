use serde::{Deserialize, Serialize};

pub const NUM_FEATURES: usize = 16;
const KRML_MAGIC: [u8; 4] = *b"KRML";
const KRML_VERSION: u32 = 1;

/// Cache-aligned 16-byte decision tree node for allocation-free microsecond GBDT inference.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TreeNode {
    pub feature_idx: u16,
    pub left_child: u16,
    pub right_child: u16,
    pub is_leaf: u16,
    pub threshold: f32,
    pub leaf_value: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GbdtForest {
    pub base_score: f32,
    pub learning_rate: f32,
    pub tree_roots: Vec<u16>,
    pub nodes: Vec<TreeNode>,
}

impl GbdtForest {
    /// Evaluates the boosted tree ensemble with zero heap allocations.
    #[inline]
    pub fn predict(&self, features: &[f32; NUM_FEATURES]) -> f32 {
        let mut acc = self.base_score;
        for &root_idx in &self.tree_roots {
            let mut idx = root_idx as usize;
            // Bounded loop guarantees termination even on untrusted serialized bytes
            for _ in 0..32 {
                let node = &self.nodes[idx];
                if node.is_leaf != 0 {
                    acc += self.learning_rate * node.leaf_value;
                    break;
                }
                let fval = features[node.feature_idx as usize % NUM_FEATURES];
                idx = if fval <= node.threshold {
                    node.left_child as usize
                } else {
                    node.right_child as usize
                };
            }
        }
        acc
    }

    pub fn train(
        xs: &[[f32; NUM_FEATURES]],
        ys: &[f32],
        num_trees: usize,
        max_depth: usize,
        learning_rate: f32,
    ) -> Self {
        assert_eq!(xs.len(), ys.len());
        assert!(!xs.is_empty());

        let base_score = ys.iter().copied().sum::<f32>() / (ys.len() as f32);
        let mut preds = vec![base_score; ys.len()];
        let mut residuals = vec![0.0f32; ys.len()];
        let mut tree_roots = Vec::with_capacity(num_trees);
        let mut nodes = Vec::new();
        let all_indices: Vec<usize> = (0..xs.len()).collect();

        for _ in 0..num_trees {
            for ((res, &y), &p) in residuals.iter_mut().zip(ys).zip(&preds) {
                *res = y - p;
            }
            let root = build_cart_node(xs, &residuals, &all_indices, 0, max_depth, &mut nodes);
            tree_roots.push(root);
            for (i, x) in xs.iter().enumerate() {
                let tree_val = eval_single_tree(&nodes, root as usize, x);
                preds[i] += learning_rate * tree_val;
            }
        }

        Self {
            base_score,
            learning_rate,
            tree_roots,
            nodes,
        }
    }
}

fn eval_single_tree(nodes: &[TreeNode], mut idx: usize, features: &[f32; NUM_FEATURES]) -> f32 {
    for _ in 0..32 {
        let n = &nodes[idx];
        if n.is_leaf != 0 {
            return n.leaf_value;
        }
        if features[n.feature_idx as usize] <= n.threshold {
            idx = n.left_child as usize;
        } else {
            idx = n.right_child as usize;
        }
    }
    0.0
}

#[allow(clippy::needless_range_loop)]
fn build_cart_node(
    xs: &[[f32; NUM_FEATURES]],
    residuals: &[f32],
    indices: &[usize],
    depth: usize,
    max_depth: usize,
    nodes: &mut Vec<TreeNode>,
) -> u16 {
    let mean = indices.iter().map(|&i| residuals[i]).sum::<f32>() / (indices.len().max(1) as f32);
    if depth >= max_depth || indices.len() <= 2 {
        let idx = nodes.len() as u16;
        nodes.push(TreeNode {
            feature_idx: 0,
            left_child: 0,
            right_child: 0,
            is_leaf: 1,
            threshold: 0.0,
            leaf_value: mean,
        });
        return idx;
    }

    let parent_sse: f32 = indices
        .iter()
        .map(|&i| {
            let d = residuals[i] - mean;
            d * d
        })
        .sum();

    if parent_sse <= 1e-7 {
        let idx = nodes.len() as u16;
        nodes.push(TreeNode {
            feature_idx: 0,
            left_child: 0,
            right_child: 0,
            is_leaf: 1,
            threshold: 0.0,
            leaf_value: mean,
        });
        return idx;
    }

    let mut best_gain = 0.0f32;
    let mut best_feat = 0usize;
    let mut best_thresh = 0.0f32;

    for feat in 0..NUM_FEATURES {
        let mut pairs: Vec<(f32, f32)> = indices
            .iter()
            .map(|&i| (xs[i][feat], residuals[i]))
            .collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));

        let total_sum: f32 = pairs.iter().map(|p| p.1).sum();
        let mut left_sum = 0.0f32;

        for split in 0..(pairs.len() - 1) {
            left_sum += pairs[split].1;
            let v_curr = pairs[split].0;
            let v_next = pairs[split + 1].0;
            if (v_next - v_curr).abs() <= 1e-6 {
                continue;
            }
            let left_n = (split + 1) as f32;
            let right_n = (pairs.len() - split - 1) as f32;
            let right_sum = total_sum - left_sum;
            let left_mean = left_sum / left_n;
            let right_mean = right_sum / right_n;

            let mut split_sse = 0.0f32;
            for (k, &(_, r)) in pairs.iter().enumerate() {
                let d = if k <= split {
                    r - left_mean
                } else {
                    r - right_mean
                };
                split_sse += d * d;
            }
            let gain = parent_sse - split_sse;
            if gain > best_gain {
                best_gain = gain;
                best_feat = feat;
                best_thresh = 0.5 * (v_curr + v_next);
            }
        }
    }

    if best_gain <= 1e-6 {
        let idx = nodes.len() as u16;
        nodes.push(TreeNode {
            feature_idx: 0,
            left_child: 0,
            right_child: 0,
            is_leaf: 1,
            threshold: 0.0,
            leaf_value: mean,
        });
        return idx;
    }

    let mut left_indices = Vec::new();
    let mut right_indices = Vec::new();
    for &i in indices {
        if xs[i][best_feat] <= best_thresh {
            left_indices.push(i);
        } else {
            right_indices.push(i);
        }
    }

    let placeholder_idx = nodes.len() as u16;
    nodes.push(TreeNode {
        feature_idx: best_feat as u16,
        left_child: 0,
        right_child: 0,
        is_leaf: 0,
        threshold: best_thresh,
        leaf_value: 0.0,
    });

    let left_child = build_cart_node(xs, residuals, &left_indices, depth + 1, max_depth, nodes);
    let right_child = build_cart_node(xs, residuals, &right_indices, depth + 1, max_depth, nodes);

    nodes[placeholder_idx as usize].left_child = left_child;
    nodes[placeholder_idx as usize].right_child = right_child;
    placeholder_idx
}

/// Complete 6-head Gradient-Boosted Decision Tree bundle (< 32 KB binary footprint).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriOsGbdtBundle {
    pub linux_readiness: GbdtForest,
    pub windows_readiness: GbdtForest,
    pub macos_readiness: GbdtForest,
    pub vcpu_ratio_regressor: GbdtForest,
    pub ram_ratio_regressor: GbdtForest,
    pub disk_gb_regressor: GbdtForest,
}

impl TriOsGbdtBundle {
    pub fn train_from_csv(csv_text: &str) -> Self {
        let mut xs = Vec::new();
        let mut y_linux = Vec::new();
        let mut y_win = Vec::new();
        let mut y_mac = Vec::new();
        let mut y_vcpu = Vec::new();
        let mut y_ram = Vec::new();
        let mut y_disk = Vec::new();

        for line in csv_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let cols: Vec<f32> = trimmed
                .split(',')
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect();
            if cols.len() < NUM_FEATURES + 6 {
                continue;
            }
            let mut feat = [0.0f32; NUM_FEATURES];
            feat.copy_from_slice(&cols[0..NUM_FEATURES]);
            xs.push(feat);
            y_linux.push(cols[NUM_FEATURES]);
            y_win.push(cols[NUM_FEATURES + 1]);
            y_mac.push(cols[NUM_FEATURES + 2]);
            y_vcpu.push(cols[NUM_FEATURES + 3]);
            y_ram.push(cols[NUM_FEATURES + 4]);
            y_disk.push(cols[NUM_FEATURES + 5]);
        }

        Self {
            linux_readiness: GbdtForest::train(&xs, &y_linux, 24, 4, 0.18),
            windows_readiness: GbdtForest::train(&xs, &y_win, 24, 4, 0.18),
            macos_readiness: GbdtForest::train(&xs, &y_mac, 28, 4, 0.18),
            vcpu_ratio_regressor: GbdtForest::train(&xs, &y_vcpu, 16, 3, 0.20),
            ram_ratio_regressor: GbdtForest::train(&xs, &y_ram, 16, 3, 0.20),
            disk_gb_regressor: GbdtForest::train(&xs, &y_disk, 20, 4, 0.20),
        }
    }

    /// Serializes the 6-forest model into a compact, checksummed binary `.krml` blob (< 32 KB).
    pub fn to_krml_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(16 * 1024);
        buf.extend_from_slice(&KRML_MAGIC);
        buf.extend_from_slice(&KRML_VERSION.to_le_bytes());

        let forests = [
            &self.linux_readiness,
            &self.windows_readiness,
            &self.macos_readiness,
            &self.vcpu_ratio_regressor,
            &self.ram_ratio_regressor,
            &self.disk_gb_regressor,
        ];
        for f in forests {
            buf.extend_from_slice(&f.base_score.to_le_bytes());
            buf.extend_from_slice(&f.learning_rate.to_le_bytes());
            buf.extend_from_slice(&(f.tree_roots.len() as u32).to_le_bytes());
            for &r in &f.tree_roots {
                buf.extend_from_slice(&r.to_le_bytes());
            }
            buf.extend_from_slice(&(f.nodes.len() as u32).to_le_bytes());
            for n in &f.nodes {
                buf.extend_from_slice(&n.feature_idx.to_le_bytes());
                buf.extend_from_slice(&n.left_child.to_le_bytes());
                buf.extend_from_slice(&n.right_child.to_le_bytes());
                buf.extend_from_slice(&n.is_leaf.to_le_bytes());
                buf.extend_from_slice(&n.threshold.to_le_bytes());
                buf.extend_from_slice(&n.leaf_value.to_le_bytes());
            }
        }
        let checksum = fnv1a_32(&buf);
        buf.extend_from_slice(&checksum.to_le_bytes());
        buf
    }

    pub fn from_krml_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 16 || bytes[0..4] != KRML_MAGIC {
            return Err("Invalid KRML magic header".to_string());
        }
        let payload_len = bytes.len() - 4;
        let expected_hash = u32::from_le_bytes(
            bytes[payload_len..bytes.len()]
                .try_into()
                .map_err(|_| "checksum slice")?,
        );
        if fnv1a_32(&bytes[..payload_len]) != expected_hash {
            return Err("KRML checksum mismatch".to_string());
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version != KRML_VERSION {
            return Err(format!("Unsupported KRML version {version}"));
        }

        let mut cursor = 8usize;
        let mut decoded = Vec::with_capacity(6);
        for _ in 0..6 {
            let base_score = read_f32(bytes, &mut cursor)?;
            let learning_rate = read_f32(bytes, &mut cursor)?;
            let roots_len = read_u32(bytes, &mut cursor)? as usize;
            let mut tree_roots = Vec::with_capacity(roots_len);
            for _ in 0..roots_len {
                tree_roots.push(read_u16(bytes, &mut cursor)?);
            }
            let nodes_len = read_u32(bytes, &mut cursor)? as usize;
            let mut nodes = Vec::with_capacity(nodes_len);
            for _ in 0..nodes_len {
                nodes.push(TreeNode {
                    feature_idx: read_u16(bytes, &mut cursor)?,
                    left_child: read_u16(bytes, &mut cursor)?,
                    right_child: read_u16(bytes, &mut cursor)?,
                    is_leaf: read_u16(bytes, &mut cursor)?,
                    threshold: read_f32(bytes, &mut cursor)?,
                    leaf_value: read_f32(bytes, &mut cursor)?,
                });
            }
            decoded.push(GbdtForest {
                base_score,
                learning_rate,
                tree_roots,
                nodes,
            });
        }

        let mut it = decoded.into_iter();
        Ok(Self {
            linux_readiness: it.next().unwrap(),
            windows_readiness: it.next().unwrap(),
            macos_readiness: it.next().unwrap(),
            vcpu_ratio_regressor: it.next().unwrap(),
            ram_ratio_regressor: it.next().unwrap(),
            disk_gb_regressor: it.next().unwrap(),
        })
    }
}

fn fnv1a_32(data: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in data {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn read_u16(bytes: &[u8], cursor: &mut usize) -> Result<u16, String> {
    if *cursor + 2 > bytes.len() {
        return Err("Unexpected EOF reading u16".to_string());
    }
    let val = u16::from_le_bytes(bytes[*cursor..*cursor + 2].try_into().unwrap());
    *cursor += 2;
    Ok(val)
}

fn read_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected EOF reading u32".to_string());
    }
    let val = u32::from_le_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(val)
}

fn read_f32(bytes: &[u8], cursor: &mut usize) -> Result<f32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected EOF reading f32".to_string());
    }
    let val = f32::from_le_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(val)
}
