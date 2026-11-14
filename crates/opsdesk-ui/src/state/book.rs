//! 通讯录状态层：**纯数据**，不依赖 `Window`、不依赖 gpui。
//!
//! 分层（见 `docs/27-refactor-execution.md` §4）：
//! - 本模块只管"数据是什么、怎么变"；
//! - I/O 交给 [`crate::infra::book_io`]；
//! - 界面只读状态、只发意图。
//!
//! 决策依据（`docs/25-decisions.md`）：
//! - U1 QQ 式一级分组；
//! - U3 搜索范围 = 主机名 / IP / 分组名（**不含备注**）；
//! - U6 主界面不允许多选。

use std::path::{Path, PathBuf};

use crate::infra::book_io::{self, Group, Host};

/// 通讯录状态。
#[derive(Debug, Default)]
pub struct BookState {
    path: PathBuf,
    groups: Vec<Group>,
    /// 当前搜索串（空 = 不过滤）
    filter: String,
    /// 当前选中的 `(组下标, 主机下标)`
    selected: Option<(usize, usize)>,
    /// 内存与磁盘是否不一致（有改动未落盘）
    dirty: bool,
}

impl BookState {
    /// 从磁盘载入；文件不存在时返回空状态（路径仍然记住）。
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let groups = book_io::load_book(&path).unwrap_or_default();
        Self {
            path,
            groups,
            filter: String::new(),
            selected: None,
            dirty: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// 可变访问（编辑弹窗回写时用）；调用方负责 `mark_dirty` + 落盘。
    pub fn groups_mut(&mut self) -> &mut Vec<Group> {
        &mut self.groups
    }

    /// 整本替换（导入用）；选中与过滤一并清掉。返回主机总数。
    pub fn replace_groups(&mut self, groups: Vec<Group>) -> usize {
        let n: usize = groups.iter().map(|g| g.hosts.len()).sum();
        self.groups = groups;
        self.selected = None;
        self.filter.clear();
        self.dirty = true;
        n
    }

    /// 标记有改动，等 `save()` 落盘。
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn selected(&self) -> Option<(usize, usize)> {
        self.selected
    }

    pub fn host_count(&self) -> usize {
        self.groups.iter().map(|g| g.hosts.len()).sum()
    }

    pub fn set_filter(&mut self, filter: impl Into<String>) {
        self.filter = filter.into();
        // 过滤后原来的选中可能不可见，直接清掉，避免"选中的行看不见"
        self.selected = None;
    }

    pub fn select(&mut self, group: usize, host: usize) {
        if self
            .groups
            .get(group)
            .is_some_and(|g| host < g.hosts.len())
        {
            self.selected = Some((group, host));
        }
    }

    /// 写盘。返回是否真的写了（没改动就不写）。
    pub fn save(&mut self) -> anyhow::Result<bool> {
        if !self.dirty {
            return Ok(false);
        }
        book_io::save_book_json(&self.path, &self.groups)?;
        self.dirty = false;
        Ok(true)
    }

    pub fn save_force(&mut self) -> anyhow::Result<()> {
        self.dirty = true;
        self.save().map(|_| ())
    }

    /// 搜索命中：空搜索串 → 全部；否则主机名 / IP / 分组名包含关键字（不区分大小写）。
    ///
    /// 返回 `Vec<(组下标, &Group, Vec<(主机下标, &Host)>)>`：组名命中时整组保留。
    pub fn visible(&self) -> Vec<(usize, &Group, Vec<(usize, &Host)>)> {
        let needle = self.filter.trim().to_lowercase();
        let mut out = Vec::new();
        for (gi, group) in self.groups.iter().enumerate() {
            let group_hit = !needle.is_empty() && group.name.to_lowercase().contains(&needle);
            let hosts: Vec<(usize, &Host)> = group
                .hosts
                .iter()
                .enumerate()
                .filter(|(_, h)| {
                    needle.is_empty()
                        || group_hit
                        || h.name.to_lowercase().contains(&needle)
                        || h.addr.to_lowercase().contains(&needle)
                })
                .collect();
            if hosts.is_empty() && !group_hit {
                continue;
            }
            out.push((gi, group, hosts));
        }
        out
    }

    // ---------------------------------------------------------------- 增删改

    /// 新增主机到指定分组；地址由 `ip:port` 拼成。
    pub fn add_host(
        &mut self,
        group: usize,
        name: &str,
        ip: &str,
        port: u16,
        note: &str,
        identity: Option<&str>,
    ) -> bool {
        if self.groups.get(group).is_none() {
            return false;
        }
        self.groups[group].hosts.push(Host {
            name: name.to_string(),
            addr: format!("{ip}:{port}"),
            identity: identity.filter(|s| !s.is_empty()).map(|s| s.to_string()),
            note: note.to_string(),
        });
        self.dirty = true;
        true
    }

    /// 改一台主机的全部可编辑字段（地址同样由 ip + port 拼）。
    pub fn edit_host(
        &mut self,
        group: usize,
        host: usize,
        name: &str,
        ip: &str,
        port: u16,
        note: &str,
        identity: Option<&str>,
    ) -> bool {
        let Some(h) = self
            .groups
            .get_mut(group)
            .and_then(|g| g.hosts.get_mut(host))
        else {
            return false;
        };
        h.name = name.to_string();
        h.addr = format!("{ip}:{port}");
        h.note = note.to_string();
        h.identity = identity.filter(|s| !s.is_empty()).map(|s| s.to_string());
        self.dirty = true;
        true
    }

    pub fn delete_host(&mut self, group: usize, host: usize) -> Option<Host> {
        let removed = self.groups.get_mut(group)?.hosts.get(host).cloned()?;
        self.groups[group].hosts.remove(host);
        self.selected = None;
        self.dirty = true;
        Some(removed)
    }

    pub fn add_group(&mut self, name: &str) -> usize {
        let name = if name.trim().is_empty() {
            format!("新分组{}", self.groups.len() + 1)
        } else {
            name.trim().to_string()
        };
        self.groups.push(Group {
            name,
            hosts: Vec::new(),
            open: true,
        });
        self.dirty = true;
        self.groups.len() - 1
    }

    pub fn rename_group(&mut self, group: usize, name: &str) -> bool {
        if name.trim().is_empty() {
            return false;
        }
        let Some(g) = self.groups.get_mut(group) else {
            return false;
        };
        g.name = name.trim().to_string();
        self.dirty = true;
        true
    }

    /// 删除分组；组里还有主机时拒绝（避免误删，用户决策 U6 的同类考虑）。
    pub fn delete_group(&mut self, group: usize) -> bool {
        match self.groups.get(group) {
            Some(g) if g.hosts.is_empty() => {
                self.groups.remove(group);
                self.selected = None;
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    /// 主机在组内上移/下移。
    pub fn move_host(&mut self, group: usize, host: usize, up: bool) -> bool {
        let Some(g) = self.groups.get_mut(group) else {
            return false;
        };
        let target = if up {
            match host.checked_sub(1) {
                Some(t) => t,
                None => return false,
            }
        } else {
            host + 1
        };
        if target >= g.hosts.len() {
            return false;
        }
        g.hosts.swap(host, target);
        self.selected = Some((group, target));
        self.dirty = true;
        true
    }

    /// 分组上移/下移。
    pub fn move_group(&mut self, group: usize, up: bool) -> bool {
        let target = if up {
            match group.checked_sub(1) {
                Some(t) => t,
                None => return false,
            }
        } else {
            group + 1
        };
        if target >= self.groups.len() {
            return false;
        }
        self.groups.swap(group, target);
        self.selected = None;
        self.dirty = true;
        true
    }

    /// 记录分组折叠态（由 Tree 的 Expanded/Collapsed 事件回填）。
    pub fn set_group_open(&mut self, group: usize, open: bool) -> bool {
        let Some(g) = self.groups.get_mut(group) else {
            return false;
        };
        if g.open == open {
            return false;
        }
        g.open = open;
        self.dirty = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(groups: Vec<Group>) -> BookState {
        BookState {
            path: PathBuf::from(":memory:"),
            groups,
            ..Default::default()
        }
    }

    fn sample() -> BookState {
        state_with(vec![
            Group {
                name: "车间".into(),
                open: true,
                hosts: vec![
                    Host {
                        name: "A线-1号".into(),
                        addr: "192.168.99.191:21118".into(),
                        identity: None,
                        note: "东侧机柜".into(),
                    },
                    Host {
                        name: "A线-2号".into(),
                        addr: "192.168.99.230:21118".into(),
                        identity: None,
                        note: String::new(),
                    },
                ],
            },
            Group {
                name: "办公".into(),
                open: true,
                hosts: vec![Host {
                    name: "文印机".into(),
                    addr: "10.0.0.7:21118".into(),
                    identity: None,
                    note: String::new(),
                }],
            },
        ])
    }

    #[test]
    fn search_matches_name_ip_and_group() {
        let mut s = sample();
        assert_eq!(s.visible().len(), 2, "空搜索 = 全部");

        s.set_filter("a线-1");
        let v = s.visible();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].2.len(), 1, "只留命中的那台");

        s.set_filter("10.0.0");
        let v = s.visible();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].2[0].1.name, "文印机");

        // 组名命中 → 整组保留
        s.set_filter("车间");
        let v = s.visible();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].2.len(), 2);
    }

    #[test]
    fn search_does_not_match_note() {
        // 决策 U3：搜索范围不含备注
        let mut s = sample();
        s.set_filter("东侧机柜");
        assert!(s.visible().is_empty(), "备注不参与搜索");
    }

    #[test]
    fn add_and_edit_host_marks_dirty() {
        let mut s = sample();
        assert!(s.add_host(0, "A线-3号", "192.168.99.231", 21118, "新机", None));
        assert_eq!(s.groups()[0].hosts.len(), 3);
        assert!(s.dirty);

        s.dirty = false;
        assert!(s.edit_host(0, 2, "A线-3号", "192.168.99.232", 32200, "改过", Some("k.bin")));
        let h = &s.groups()[0].hosts[2];
        assert_eq!(h.addr, "192.168.99.232:32200");
        assert_eq!(h.note, "改过");
        assert_eq!(h.identity.as_deref(), Some("k.bin"));
        assert!(s.dirty);
    }

    #[test]
    fn delete_group_refuses_when_not_empty() {
        let mut s = sample();
        assert!(!s.delete_group(0), "有主机的分组不允许删");
        let empty = s.add_group("空组");
        assert!(s.delete_group(empty), "空分组可以删");
    }

    #[test]
    fn move_host_and_group_respect_bounds() {
        let mut s = sample();
        assert!(!s.move_host(0, 0, true), "第一台不能上移");
        assert!(s.move_host(0, 0, false));
        assert_eq!(s.groups()[0].hosts[0].name, "A线-2号");
        assert_eq!(s.selected(), Some((0, 1)), "移动后选中跟随");

        assert!(s.move_group(1, true));
        assert_eq!(s.groups()[0].name, "办公");
    }

    #[test]
    fn group_open_state_tracks_change() {
        let mut s = sample();
        assert!(!s.set_group_open(0, true), "没变化就不算脏");
        assert!(s.set_group_open(0, false));
        assert!(!s.groups()[0].open);
        assert!(s.dirty);
    }

    #[test]
    fn save_is_noop_when_clean() {
        let mut s = sample();
        assert!(!s.save().expect("clean save"), "没改动不写盘");
    }
}
