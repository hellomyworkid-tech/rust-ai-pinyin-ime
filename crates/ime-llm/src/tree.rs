//! 跨调用留着的前缀树：算过的 token 都留着，下一次打分遇到同样的开头就接着用。只管记账，不碰后端。
//!
//! 每个节点是一个算过的 token，编号就是它的 KV 单元在缓存里的先后：新算的加在最后，腾地方时留下的依次挪到最前面
//! （[`PrefixTree::make_room`]）。所以一个 token 的单元总排在它前面那些 token 的后面，和从头算一遍时一样。
//! 这个先后不能乱：llama.cpp 的注意力按单元的先后把半精度的数加起来，先后不同，舍入就不同
//! （Qwen2.5-0.5B 的全精度文件上，得分最多差过 0.004 nat）。

use std::cmp::Reverse;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Node {
    /// 前一个 token 的编号，总比自己的小；`None` 表示这是第一个 token
    pub parent: Option<usize>,
    pub token: i32,
    /// 它之后的概率分布也留着
    pub has_row: bool,
    /// 最近一次用到是在第几轮
    used: u64,
}

#[derive(Debug, Default)]
pub(crate) struct PrefixTree {
    pub nodes: Vec<Node>,
    round: u64,
}

impl PrefixTree {
    /// 新的一轮：此后找到的和新加的都算这一轮用到的
    pub fn begin_round(&mut self) {
        self.round += 1;
    }

    /// 接在 `parent` 后面的 `token`
    pub fn find(&mut self, parent: Option<usize>, token: i32) -> Option<usize> {
        let i = self.nodes.iter().position(|n| n.token == token && n.parent == parent)?;
        self.nodes[i].used = self.round;
        Some(i)
    }

    pub fn insert(&mut self, parent: Option<usize>, token: i32) -> usize {
        self.nodes.push(Node { parent, token, has_row: false, used: self.round });
        self.nodes.len() - 1
    }

    /// 从第一个 token 到 `last` 的编号
    pub fn path(&self, last: Option<usize>) -> Vec<usize> {
        let mut path: Vec<usize> = std::iter::successors(last, |&i| self.nodes[i].parent).collect();
        path.reverse();
        path
    }

    /// 只留下最近用到的 `keep` 个（这一轮用到的都留），依次挪到最前面。
    /// 返回留下的那些原来的编号，从小到大：第 `i` 个现在的编号就是 `i`
    pub fn make_room(&mut self, keep: usize) -> Vec<usize> {
        let in_use = self.nodes.iter().filter(|n| n.used == self.round).count();
        // 用到一个 token 就用到了它前面所有的 token，所以这样排，一个 token 总在它前面那些的后面，不会只留下后半截
        let mut kept: Vec<usize> = (0..self.nodes.len()).collect();
        kept.sort_by_key(|&i| (Reverse(self.nodes[i].used), i));
        kept.truncate(keep.max(in_use));
        kept.sort_unstable();
        self.nodes = kept
            .iter()
            .map(|&i| {
                let node = self.nodes[i];
                Node { parent: node.parent.and_then(|p| kept.binary_search(&p).ok()), ..node }
            })
            .collect();
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn making_room_keeps_the_most_recent_and_never_orphans_a_token() {
        let mut tree = PrefixTree::default();
        // 第 1 轮：1 2 3 和 1 2 4；第 2 轮：1 5；第 3 轮：1 2 4 6
        tree.begin_round();
        let a = tree.insert(None, 1);
        let b = tree.insert(Some(a), 2);
        tree.insert(Some(b), 3);
        let c = tree.insert(Some(b), 4);
        tree.begin_round();
        assert_eq!(tree.find(None, 1), Some(a));
        tree.insert(Some(a), 5);
        tree.begin_round();
        assert_eq!((tree.find(None, 1), tree.find(Some(a), 2), tree.find(Some(b), 4)), (Some(a), Some(b), Some(c)));
        assert_eq!((tree.find(None, 2), tree.find(Some(a), 3)), (None, None), "同一个 token 接在别处不算");
        let d = tree.insert(Some(c), 6);
        tree.nodes[d].has_row = true;
        assert_eq!(tree.path(Some(d)), [a, b, c, d]);
        assert_eq!(tree.path(None), [0; 0]);

        // 留 5 个：去掉最久没用到的「3」，其余保持原来的先后
        assert_eq!(tree.make_room(5), [0, 1, 3, 4, 5]);
        let tokens = |tree: &PrefixTree| tree.nodes.iter().map(|n| (n.token, n.parent)).collect::<Vec<_>>();
        assert_eq!(tokens(&tree), [(1, None), (2, Some(0)), (4, Some(1)), (5, Some(0)), (6, Some(2))]);
        assert!(tree.nodes[4].has_row);
        // 要留的比这一轮用到的还少：这一轮用到的都留
        assert_eq!(tree.make_room(0), [0, 1, 2, 4]);
        assert_eq!(tokens(&tree), [(1, None), (2, Some(0)), (4, Some(1)), (6, Some(2))]);
        // 换了一轮、什么都没用到，也不会留下接不上的半截
        tree.begin_round();
        assert_eq!(tree.make_room(2), [0, 1]);
        assert_eq!(tokens(&tree), [(1, None), (2, Some(0))]);
    }
}
