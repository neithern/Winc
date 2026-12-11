//! 终端内查找条状态、增量历史搜索与匹配跳转。

use super::*;

impl TincApp {
    /// 打开查找条（`⌘F`）。
    pub(super) fn open_find(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let (id, history) = (tab.id, tab.history);
        if self.find.as_ref().is_none_or(|f| f.tab != id) {
            let loaded = history.0 >= history.1;
            self.find = Some(TermFind {
                tab: id,
                field: TextField::default(),
                chunks: Vec::new(),
                loaded,
                case_sensitive: false,
                whole_word: false,
                regex: false,
                invalid: false,
                matches: Vec::new(),
                current: None,
                matcher: None,
                scan: None,
                stale: false,
                refreshed: None,
            });
            if !loaded {
                self.request_history(id, history, ReqKind::Find);
            }
        }
        if let Some(find) = &mut self.find {
            find.field.select_all();
        }
        self.ime.field_preedit.clear();
        self.set_focus(Focus::Find);
        self.reset_blink();
        self.recompute_find();
        self.request_redraw();
    }

    /// 关闭查找条。
    pub(super) fn close_find(&mut self) {
        self.find = None;
        self.ime.field_preedit.clear();
        self.requests.retain(|r| r.2 != ReqKind::Find);
        self.settle_focus();
        self.request_redraw();
    }

    /// 重新计算查找条的全部匹配（先跑 3ms 初始时间片，剩余部分在后续帧增量扫描）。
    pub(super) fn recompute_find(&mut self) {
        self.restart_find();
        if self.continue_find(FIRST_FIND_SLICE) {
            self.request_redraw();
        }
    }

    pub(super) fn restart_find(&mut self) {
        let Some(find) = &mut self.find else {
            return;
        };
        let query = find.field.text();
        find.matches.clear();
        find.current = None;
        find.invalid = false;
        find.matcher = None;
        find.scan = None;
        find.stale = false;
        find.refreshed = None;
        if query.is_empty() {
            return;
        }
        match TextSearch::new(
            query,
            find.case_sensitive,
            find.whole_word,
            find.regex,
        ) {
            Ok(m) => {
                find.matcher = Some(m);
                find.scan = self
                    .tabs
                    .iter()
                    .flat_map(|t| t.panes())
                    .find(|p| p.id == find.tab)
                    .map(|p| p.history.0);
            }
            Err(_) => {
                find.invalid = true;
            }
        }
    }

    pub(super) fn continue_find(&mut self, budget: Duration) -> bool {
        let Some(find) = &self.find else {
            return false;
        };
        if find.scan.is_none() || find.matcher.is_none() {
            return false;
        }
        let tab_id = find.tab;
        let Some(tab) = self
            .tabs
            .iter()
            .flat_map(|t| t.panes())
            .find(|p| p.id == tab_id)
        else {
            if let Some(f) = &mut self.find {
                f.scan = None;
            }
            return false;
        };
        let hist_start = tab.history.0;
        let hist_end = tab.history.1;
        let total_end = hist_end + tab.rows.len() as u64;

        let find = self.find.as_mut().expect("checked above");
        let Some(matcher) = &find.matcher else {
            find.scan = None;
            return false;
        };
        let mut cursor = find.scan.unwrap_or(hist_start).max(hist_start);
        let start_time = Instant::now();
        let prev_len = find.matches.len();

        while cursor < hist_end {
            let next_chunk = find
                .chunks
                .iter()
                .filter(|(s, c)| !c.is_empty() && *s + c.len() as u64 > cursor)
                .min_by_key(|(s, _)| *s);
            let Some(&(c_start, ref chunk)) = next_chunk else {
                cursor = hist_end;
                break;
            };
            if cursor < c_start {
                cursor = c_start;
            }
            if cursor >= hist_end {
                cursor = hist_end;
                break;
            }
            let end_in_chunk = (hist_end - c_start).min(chunk.len() as u64) as usize;
            let mut idx = (cursor - c_start) as usize;
            while idx < end_in_chunk {
                let line = c_start + idx as u64;
                let text = &chunk[idx].0;
                for (a, b) in matcher.find_all(text) {
                    find.matches.push((
                        Point {
                            line,
                            col: col_at(text, a),
                        },
                        Point {
                            line,
                            col: col_at(text, b),
                        },
                    ));
                }
                idx += 1;
                cursor = line + 1;
                if idx & 63 == 0 && start_time.elapsed() >= budget {
                    find.scan = Some(cursor);
                    return true;
                }
            }
        }

        while cursor < total_end {
            let r = (cursor - hist_end) as usize;
            let Some(row) = tab.rows.get(r) else {
                break;
            };
            let text = logical_text(row);
            for (a, b) in matcher.find_all(text) {
                find.matches.push((
                    Point {
                        line: cursor,
                        col: col_at(text, a),
                    },
                    Point {
                        line: cursor,
                        col: col_at(text, b),
                    },
                ));
            }
            cursor += 1;
            if r & 63 == 63 && start_time.elapsed() >= budget {
                find.scan = Some(cursor);
                return true;
            }
        }

        find.scan = None;
        let should_reveal = find.current.is_none() && !find.matches.is_empty();
        if should_reveal {
            find.current = Some(find.matches.len() - 1);
        }
        let changed = find.matches.len() != prev_len || should_reveal;
        if should_reveal {
            self.reveal_find_match();
        }
        changed
    }

    pub(super) fn find_tick(&mut self) -> bool {
        let Some(find) = &mut self.find else {
            return false;
        };
        if find.scan.is_some() {
            self.continue_find(FIND_SLICE);
            return self.find.as_ref().is_some_and(|f| f.scan.is_some());
        }
        if find.stale && find.refreshed.is_none_or(|t| t.elapsed() >= FIND_REFRESH) {
            find.stale = false;
            find.refreshed = Some(Instant::now());
            self.restart_find();
            self.continue_find(FIND_SLICE);
            return self.find.as_ref().is_some_and(|f| f.scan.is_some());
        }
        false
    }

    /// 切换上一处（`older`）或下一处匹配。
    pub(super) fn step_find(&mut self, older: bool) {
        let Some(find) = &mut self.find else {
            return;
        };
        let n = find.matches.len();
        if n == 0 {
            return;
        }
        find.current = Some(match find.current {
            Some(i) if older => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None => n - 1,
        });
        self.reveal_find_match();
    }

    pub(super) fn reveal_find_match(&mut self) {
        let Some((tab_id, start, end)) = self.find.as_ref().and_then(|f| {
            let (s, e) = f.current.and_then(|i| f.matches.get(i)).copied()?;
            Some((f.tab, s, e))
        }) else {
            return;
        };
        self.rect_select = None;
        if let Some(tab) = self.pane_by_id_mut(tab_id) {
            tab.selection = Some(Selection {
                anchor: start,
                head: end,
                unit: Unit::Char,
            });
            tab.reveal(start.line);
        }
        self.clear_find_bar(tab_id, start, end);
        self.fetch_missing_history_for(tab_id);
        self.request_redraw();
    }

    /// 若当前高亮命中被窗格右上角查找条遮挡，向下滚动留出空间。
    pub(super) fn clear_find_bar(&mut self, tab_id: u16, start: Point, end: Point) {
        let Some(bar) = self.find_bar_rect() else {
            return;
        };
        let Some(card) = self.pane_rect_by_id(tab_id) else {
            return;
        };
        let grid = Self::grid_rect_for(card);
        let lh = self.fonts.terminal_line_height;
        let cell = self.metrics.terminal_cell;
        let delta = {
            let Some(tab) = self.pane_by_id(tab_id) else {
                return;
            };
            let (first, cut) = tab.viewport();
            let origin = grid.y - cut * lh;
            let display = tab.display_of(start.line);
            let y = origin + display.saturating_sub(first) as f32 * lh;
            let right = grid.x + end.col as f32 * cell;
            if display >= first && y < bar.bottom() && right > bar.x {
                Some(f64::from(((bar.bottom() - y) / lh.max(1.0)).ceil()))
            } else {
                None
            }
        };
        if let Some(delta) = delta
            && let Some(tab) = self.pane_by_id_mut(tab_id)
        {
            let (pos, _) = tab.scroll_position();
            tab.set_scroll_position(pos + delta);
        }
    }
}
