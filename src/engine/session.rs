use super::{
    Snapshot,
    decoder::{Candidate, Decoder, Kind},
};
use crate::config::{self, Mode, Scheme, ShortcutKey};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Char(char),
    Space,
    Enter,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    PanelPageUp,
    PanelPageDown,
    Home,
    End,
    ShiftDown,
    ShiftUp,
    Other,
    Click(usize),
}

#[derive(Debug, Default)]
pub struct Action {
    pub handled: bool,
    pub commit: Option<String>,
    pub learned: Vec<String>,
    pub mode_changed: bool,
}

impl Action {
    fn consumed() -> Self {
        Self {
            handled: true,
            ..Self::default()
        }
    }
    fn submit(text: String) -> Self {
        Self {
            commit: Some(text),
            ..Self::consumed()
        }
    }
}

struct Locked {
    original: String,
    choice: Candidate,
}

pub struct Session {
    snapshot: Snapshot,
    decoder: Decoder,
    pub mode: Mode,
    pub app: Option<String>,
    remembered: Option<Mode>,
    pub private_field: bool,
    sensitive: bool,
    focused: bool,
    shift: Option<u64>,
    last_digit: bool,
    paging_period: bool,
    after_han: bool,
    context: String,
    locked: Vec<Locked>,
    input: String,
    cursor: usize,
    pub candidates: Vec<Candidate>,
    pub highlight: usize,
    pub hint: Option<&'static str>,
    pub practice: bool,
    pub manual_privacy: bool,
    pub traditional: bool,
    pub punctuation: bool,
    pub full_width: bool,
    pub no_learning: bool,
    pub version: u64,
}

impl Session {
    pub fn new(snapshot: &Snapshot) -> Self {
        let c = &snapshot.config;
        Self {
            snapshot: snapshot.clone(),
            decoder: Decoder::default(),
            mode: c.mode,
            app: None,
            remembered: None,
            private_field: false,
            sensitive: false,
            focused: true,
            shift: None,
            last_digit: false,
            paging_period: false,
            after_han: false,
            context: String::new(),
            locked: vec![],
            input: String::new(),
            cursor: 0,
            candidates: vec![],
            highlight: 0,
            hint: None,
            practice: false,
            manual_privacy: false,
            traditional: c.traditional,
            punctuation: c.chinese_punctuation,
            full_width: c.full_width,
            no_learning: false,
            version: 0,
        }
    }

    pub fn focus(&mut self, app: Option<String>, remembered: Option<Mode>, snapshot: &Snapshot) {
        self.reset();
        self.focused = true;
        self.snapshot = snapshot.clone();
        self.mode = snapshot.config.mode;
        self.traditional = snapshot.config.traditional;
        self.punctuation = snapshot.config.chinese_punctuation;
        self.full_width = snapshot.config.full_width;
        self.identify(app, remembered);
    }

    /// The host may attach the application ID to an already focused context.
    /// Don't drop its first keystrokes while the host negotiates capabilities.
    pub fn identify(&mut self, app: Option<String>, remembered: Option<Mode>) {
        self.app = app;
        let cfg = &self.snapshot.config;
        self.remembered = remembered.filter(|_| self.app.is_some() && cfg.remember);
        let rule = cfg.app_rule(self.app.as_deref(), self.remembered);
        self.mode = rule.mode.unwrap_or(self.mode);
        self.no_learning = rule.disable_learning;
        if self.mode != Mode::Chinese {
            self.reset();
        }
    }
    pub fn blur(&mut self) {
        self.reset();
        self.focused = false;
        self.app = None;
        self.remembered = None;
    }

    pub fn reset(&mut self) {
        self.cancel();
        self.shift = None;
        self.last_digit = false;
        self.after_han = false;
        self.context.clear();
    }

    fn cancel(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.paging_period = false;
        self.locked.clear();
        self.input.clear();
        self.cursor = 0;
        self.hint = None;
        self.decoder.reset();
        self.candidates.clear();
        self.highlight = 0;
    }

    pub fn set_content(&mut self, sensitive: bool, private: bool) {
        if sensitive || self.private_field != private {
            self.reset();
        }
        self.sensitive = sensitive;
        self.private_field = private;
    }

    pub fn private(&self) -> bool {
        self.sensitive || self.private_field || self.manual_privacy || self.snapshot.config.privacy
    }
    pub fn input_enabled(&self) -> bool {
        self.snapshot.config.enabled
            && self.snapshot.resources.is_some()
            && !self.sensitive
            && self.mode != Mode::Bypass
    }
    pub fn accepts_context(&self) -> bool {
        self.focused
            && !self.private()
            && self.input_enabled()
            && self.snapshot.config.surrounding
            && self.mode == Mode::Chinese
    }
    pub fn set_context(&mut self, before: &str) {
        let next = if self.accepts_context() {
            let idx = before.char_indices().rev().nth(63).map_or(0, |(i, _)| i);
            &before[idx..]
        } else {
            ""
        };
        if self.context != next {
            self.context.clear();
            self.context.push_str(next);
            // Preserve the visible numbering, but score the next edit against
            // the new context even if its initial letters have not changed.
            if self.locked.is_empty() {
                self.decoder.reset();
            }
        }
    }
    pub fn composing(&self) -> bool {
        !self.input.is_empty() || !self.locked.is_empty()
    }
    fn selected(&self) -> String {
        self.locked.iter().map(|l| l.choice.text.as_str()).collect()
    }
    pub fn preedit(&self) -> (String, usize) {
        let mut s = self.selected();
        let pos = s.chars().count() + self.cursor;
        s.push_str(&self.input);
        (s, pos)
    }
    pub fn pending_chars(&self) -> usize {
        // Only ASCII keystrokes enter the editable buffer.
        self.input.len()
    }
    pub fn page_size(&self) -> usize {
        self.snapshot.config.page_size
    }
    pub fn page(&self) -> usize {
        self.highlight / self.page_size()
    }
    pub fn config(&self) -> &config::Config {
        &self.snapshot.config
    }

    fn technical(&self) -> bool {
        let s = self.input.as_bytes();
        self.snapshot.config.technical
            && (self
                .input
                .contains(['/', '@', '\\', ':', '.', '_', '+', '?', '=', '-', '#', '~'])
                || matches!(s, [b'v' | b'V', b'0'..=b'9', ..]))
    }

    fn refresh(&mut self, now: u64) {
        self.version = self.version.wrapping_add(1);
        self.highlight = 0;
        self.hint = None;
        if self.technical() {
            self.candidates.clear();
            self.decoder.reset();
            return;
        }
        let prefix = if self.locked.is_empty() {
            self.context.clone()
        } else {
            self.selected()
        };
        let mut snap = self.snapshot.clone();
        if self.traditional != snap.config.traditional {
            Arc::make_mut(&mut snap.config).traditional = self.traditional;
        }
        self.candidates = self
            .decoder
            .decode(&self.input, &prefix, &snap, self.private(), now);
    }

    fn insert(&mut self, c: char, now: u64) -> Action {
        if self.input.len() >= 4096 || (!self.technical() && self.input.len() >= 128) {
            self.hint = Some(tr!("Confirm the current input first"));
            return Action::consumed();
        }
        self.input.insert(self.cursor, c);
        self.cursor += 1;
        self.refresh(now);
        Action::consumed()
    }

    fn finish(&mut self, mut text: String, tail: &str, learn: bool) -> Action {
        text.push_str(tail);
        self.after_han = text.chars().next_back().is_some_and(super::pinyin::is_han);
        let mut action = Action::submit(text);
        if learn
            && self.snapshot.config.learning
            && !self.practice
            && !self.private()
            && !self.no_learning
        {
            action.learned = self
                .locked
                .iter()
                .flat_map(|s| s.choice.keys.iter().map(ToString::to_string))
                .collect();
        }
        self.cancel();
        action
    }

    fn confirm(&mut self, index: usize, tail: &str, now: u64, explicit: bool) -> Action {
        let Some(choice) = self.candidates.get(index).cloned() else {
            if self.input.is_empty() && !self.locked.is_empty() && !explicit {
                return self.finish(self.selected(), tail, true);
            }
            if !explicit {
                self.hint = Some(tr!(
                    "No candidates. Press Enter to insert the original text"
                ));
            }
            return Action::consumed();
        };
        if (!tail.is_empty() && choice.end != self.input.len())
            || (choice.kind == Kind::Completion && !explicit)
        {
            self.hint = Some(tr!("Select a candidate first"));
            return Action::consumed();
        }
        let end = choice.end + usize::from(self.input[choice.end..].starts_with('\''));
        let original = self.input.drain(..end).collect();
        self.locked.push(Locked { original, choice });
        if self.input.is_empty() {
            return self.finish(self.selected(), tail, true);
        }
        self.decoder.reset();
        self.cursor = self.input.len();
        self.refresh(now);
        Action::consumed()
    }

    pub fn toggle(&mut self, which: &str) {
        match which {
            "mode" => {
                self.mode = if self.mode == Mode::Chinese {
                    Mode::English
                } else {
                    Mode::Chinese
                };
                if self.snapshot.config.remember && self.app.is_some() && !self.private() {
                    self.remembered = Some(self.mode);
                }
            }
            "privacy" => self.manual_privacy = !self.manual_privacy,
            "traditional" => self.traditional = !self.traditional,
            "punctuation" => self.punctuation = !self.punctuation,
            "full_width" => self.full_width = !self.full_width,
            _ => return,
        }
        self.reset();
    }
    pub fn update(&mut self, snapshot: &Snapshot) {
        if snapshot.revision != self.snapshot.revision {
            let new = &snapshot.config;
            let old = self.snapshot.config.clone();
            if !new.remember {
                self.remembered = None;
            }
            let rule = new.app_rule(self.app.as_deref(), self.remembered);
            if new.privacy != old.privacy
                || snapshot.personal.generation != self.snapshot.personal.generation
                || snapshot.resources.is_none()
                || !new.enabled
                || rule.mode == Some(Mode::Bypass)
                || (!new.learning && old.learning)
                || rule.disable_learning != self.no_learning
                || (!new.surrounding && old.surrounding)
            {
                self.reset();
            }
            if self.composing() {
                return;
            }
            if new.traditional != old.traditional {
                self.traditional = new.traditional;
            }
            if new.chinese_punctuation != old.chinese_punctuation {
                self.punctuation = new.chinese_punctuation;
            }
            if new.full_width != old.full_width {
                self.full_width = new.full_width;
            }
            if new.mode != old.mode
                || new.remember != old.remember
                || rule.mode != old.app_rule(self.app.as_deref(), self.remembered).mode
            {
                self.mode = rule.mode.unwrap_or(new.mode);
            }
            self.no_learning = rule.disable_learning;
        } else if self.composing() {
            return;
        }
        self.snapshot = snapshot.clone();
    }

    pub fn handle(&mut self, key: Key, mods: u8, millis: u64, snapshot: &Snapshot) -> Action {
        self.update(snapshot);
        if !self.focused || !self.input_enabled() {
            return Action::default();
        }
        let now = millis / 1000;
        let shift = self.shift.take();
        let active = self.composing();
        let paging_period = !matches!(key, Key::ShiftDown | Key::ShiftUp)
            && std::mem::take(&mut self.paging_period);
        let combo = match key {
            Key::ShiftDown => {
                if !active && mods & !1 == 0 && shift.is_none() {
                    self.shift = Some(millis);
                }
                return Action::default();
            }
            Key::ShiftUp
                if !active
                    && mods & !1 == 0
                    && shift.is_some_and(|t| millis.saturating_sub(t) <= 300) =>
            {
                Some((0, ShortcutKey::Shift))
            }
            Key::Char(c)
                if mods & !1 != 0
                    || (active && "-=,.[]".contains(c) && !self.candidates.is_empty()) =>
            {
                Some((mods, ShortcutKey::Char(c.to_ascii_lowercase())))
            }
            Key::Space if mods != 0 => Some((mods, ShortcutKey::Char(' '))),
            Key::PageUp => Some((mods, ShortcutKey::PageUp)),
            Key::PageDown => Some((mods, ShortcutKey::PageDown)),
            _ => None,
        };
        if let Some(binding) = combo {
            let map = &self.snapshot.config.shortcuts;
            if active {
                for name in ["page_up", "page_down"] {
                    if config::binding(map, name).and_then(config::shortcut) == Some(binding) {
                        return self.turn_page(name == "page_down");
                    }
                }
                if let (0, ShortcutKey::Char(c)) = binding
                    && self.candidates.len() > self.page_size()
                    && let Some((prev, next)) = self.config().effective_page_keys().pair()
                {
                    // Keep hyphens in git-branch and punctuation on the first page.
                    if c == prev && self.page() > 0 {
                        return self.turn_page(false);
                    }
                    if c == next {
                        // A letter immediately after the first period distinguishes
                        // a domain like example.com from a candidate selection.
                        self.paging_period = c == '.'
                            && self.snapshot.config.technical
                            && self.highlight == 0
                            && self.cursor == self.input.len()
                            && self.locked.is_empty();
                        return self.turn_page(true);
                    }
                }
            } else if let Some((name, _)) = map.iter().find(|(action, value)| {
                !matches!(action.as_str(), "page_up" | "page_down")
                    && config::shortcut(value) == Some(binding)
            }) {
                let name = name.clone();
                self.toggle(&name);
                return Action {
                    mode_changed: true,
                    ..Action::consumed()
                };
            }
        }
        // A Shift edge isn't a text boundary. In particular, on a US
        // keyboard the port separator after a digit is typed with Shift+;.
        if key == Key::ShiftUp {
            return Action::default();
        }
        let previous_digit = std::mem::take(&mut self.last_digit);
        let after_han = std::mem::take(&mut self.after_han);
        if mods & !1 != 0 || self.mode == Mode::English {
            return Action::default();
        }
        let technical = self.snapshot.config.technical;
        if let Key::Char(c) = key {
            if technical && self.technical() && c.is_ascii_graphic() {
                return self.insert(c, now);
            }
            if c.is_ascii_alphabetic() {
                if paging_period {
                    self.insert('.', now);
                }
                return self.insert(c, now);
            }
            if c.is_ascii_digit() {
                if !active {
                    self.last_digit = true;
                    if self.full_width {
                        return Action::submit(full_width(c).unwrap().to_string());
                    }
                    return Action::default();
                }
                if technical
                    && (matches!(self.input.as_str(), "v" | "V")
                        || self.input.bytes().any(|b| b.is_ascii_uppercase())
                        || (self.snapshot.config.developer && self.developer_prefix(c)))
                {
                    return self.insert(c, now);
                }
                if c != '0' {
                    return self.choose_page((c as u8 - b'1') as usize, now);
                }
                return Action::consumed();
            }
            if technical && previous_digit && matches!(c, '.' | ':') {
                return Action::default();
            }
            if technical
                && (matches!(c,'/'|'\\'|'~'|'.' if !active && !(after_han && matches!(c,'.'|'\\')))
                    || (active
                        && (matches!(c, '@' | '_' | '/' | '\\' | '-' | '+')
                            || (c == ':'
                                && matches!(
                                    self.input.as_str(),
                                    "https" | "http" | "ftp" | "ssh"
                                ))
                            || (c == '.'
                                && self.candidates.first().is_none_or(|x| {
                                    x.end < self.input.len()
                                        || x.kind != Kind::Exact
                                        || !x.text.chars().any(super::pinyin::is_han)
                                })))))
            {
                return self.insert(c, now);
            }
            if active
                && (c == '\''
                    || (c == ';'
                        && matches!(
                            self.snapshot.config.scheme,
                            Scheme::Microsoft | Scheme::Custom
                        )))
            {
                return self.insert(c, now);
            }
            let mapped = if self.punctuation {
                punctuation(c)
            } else {
                None
            };
            let mapped = mapped.or_else(|| self.full_width.then(|| full_width(c)).flatten());
            if c.is_ascii_punctuation() && active {
                return self.confirm(self.highlight, &mapped.unwrap_or(c).to_string(), now, false);
            }
            if let Some(p) = mapped {
                return Action::submit(p.to_string());
            }
        }
        if !active {
            if self.full_width && key == Key::Space {
                return Action::submit("　".into());
            }
            return Action::default();
        }
        let n = self.candidates.len();
        self.hint = None;
        match key {
            Key::Space if self.technical() => {
                return self.finish(self.selected() + &self.input, " ", false);
            }
            Key::Space => return self.confirm(self.highlight, "", now, self.highlight > 0),
            Key::Enter => {
                let mut raw: String = self.locked.iter().map(|l| l.original.as_str()).collect();
                raw.push_str(&self.input);
                return self.finish(raw, "", false);
            }
            Key::Click(i) => return self.choose_page(i, now),
            Key::Escape => self.cancel(),
            Key::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.input.remove(self.cursor);
                } else if let Some(prev) = self.locked.pop() {
                    self.cursor = prev.original.len();
                    self.input.insert_str(0, &prev.original);
                    self.decoder.reset();
                }
                self.refresh(now);
            }
            Key::Delete => {
                if self.cursor < self.input.len() {
                    self.input.remove(self.cursor);
                    self.refresh(now);
                }
            }
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.input.len(),
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(self.input.len()),
            Key::Up => self.highlight = self.highlight.saturating_sub(1),
            Key::Down => self.highlight = (self.highlight + 1).min(n.saturating_sub(1)),
            // The panel sends semantic actions, independently of key bindings.
            Key::PanelPageUp | Key::PanelPageDown => {
                return self.turn_page(key == Key::PanelPageDown);
            }
            _ => return Action::default(),
        }
        Action::consumed()
    }

    fn turn_page(&mut self, next: bool) -> Action {
        self.hint = None;
        let n = self.candidates.len();
        if next {
            if (self.page() + 1) * self.page_size() < n {
                self.highlight = (self.highlight + self.page_size()).min(n - 1);
            }
        } else if self.page() > 0 {
            self.highlight -= self.page_size();
        }
        Action::consumed()
    }

    fn developer_prefix(&self, digit: char) -> bool {
        let prefix = format!("{}{digit}", self.input);
        (!self.private()
            && self
                .snapshot
                .config
                .spellings
                .keys()
                .any(|s| s.starts_with(&prefix)))
            || self
                .snapshot
                .resources
                .as_ref()
                .and_then(|r| r.developer.as_ref())
                .is_some_and(|d| d.codes.keys().any(|s| s.starts_with(&prefix)))
    }

    fn choose_page(&mut self, i: usize, now: u64) -> Action {
        if i >= self.page_size() {
            return Action::consumed();
        }
        self.confirm(self.page() * self.page_size() + i, "", now, true)
    }
}

fn punctuation(c: char) -> Option<char> {
    Some(match c {
        ',' => '，',
        '.' => '。',
        '!' => '！',
        '?' => '？',
        ':' => '：',
        ';' => '；',
        '(' => '（',
        ')' => '）',
        '[' => '【',
        ']' => '】',
        '<' => '《',
        '>' => '》',
        '\\' => '、',
        _ => return None,
    })
}
fn full_width(c: char) -> Option<char> {
    c.is_ascii_graphic()
        .then(|| char::from_u32(c as u32 + 0xfee0))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fixture;
    fn key(s: &mut Session, k: Key) -> Action {
        let snap = s.snapshot.clone();
        s.handle(k, 0, 2000, &snap)
    }
    fn type_in(s: &mut Session, raw: &str) {
        for c in raw.chars() {
            let action = key(s, Key::Char(c));
            assert!(
                action.handled && action.commit.is_none(),
                "{raw} consumed {c} incorrectly"
            );
        }
    }
    fn first(s: &Session) -> Vec<&str> {
        s.candidates
            .iter()
            .take(5)
            .map(|c| c.text.as_str())
            .collect()
    }
    #[test]
    fn default_cases() {
        for (input, expected, top) in [
            ("nihao", "你好", true),
            ("nh", "你好", false),
            ("zhang'yijc", "樟宜机场", true),
            ("tian", "天", true),
            ("tian", "田", false),
            ("tian", "提案", false),
            ("ti'an", "提案", true),
            ("xinjiapo", "新加坡", true),
            ("xinjiapoguolidaxue", "新加坡国立大学", true),
            ("wujielu", "乌节路", true),
            ("basha", "巴刹", true),
            ("zuwu", "组屋", false),
            ("lv", "绿", false),
            ("nv", "女", false),
            ("nihhao", "你好", true),
            ("shengjiDockerbanben", "升级Docker版本", true),
            ("docker", "Docker", true),
            ("rust", "Rust", true),
            ("k8s", "Kubernetes", true),
            ("jintiantianqihenhao", "今天天气很好", true),
            ("woxihuanxuexizhongwen", "我喜欢学习中文", true),
        ] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, input);
            let got = first(&s);
            assert!(
                if top {
                    got.first() == Some(&expected)
                } else {
                    got.contains(&expected)
                },
                "{input} {got:?}"
            );
            if input == "ti'an" {
                assert!(!got.contains(&"天"));
            }
        }
    }
    #[test]
    fn compose_full_abbreviated_and_corrected_tokens() {
        let snap = fixture();
        assert!(!snap.config.rerank);
        assert!(snap.resources.as_ref().unwrap().reranker.is_none());
        for (raw, phrase, kind) in [
            ("fadianyou", "发电邮", Kind::Exact),
            ("womendaditie", "我们搭地铁", Kind::Exact),
            ("woxiangchichaoguotiao", "我想吃炒粿条", Kind::Exact),
            ("woqudonghaian", "我去东海岸", Kind::Exact),
            ("wozaijiaban", "我在加班", Kind::Exact),
            (
                "xianbeifenshujukuzaishengji",
                "先备份数据库再升级",
                Kind::Exact,
            ),
            (
                "xianbaqianfangzaizhuozishang",
                "先把钱放在桌子上",
                Kind::Exact,
            ),
            ("woshichengxuyuan", "我是程序员", Kind::Exact),
            ("zheshiwomaide", "这是我买的", Kind::Exact),
            ("woxiangqxjp", "我想去新加坡", Kind::Abbreviated),
            ("woxqxinjiapo", "我想去新加坡", Kind::Abbreviated),
            ("woxqgy", "我想去公园", Kind::Abbreviated),
            ("woxiangqubsz", "我想去巴士站", Kind::Abbreviated),
            ("womenjtkh", "我们今天开会", Kind::Abbreviated),
            ("kaf", "咖啡", Kind::Abbreviated),
            ("diann", "电脑", Kind::Abbreviated),
            ("wozailouxiadenni", "我在楼下等你", Kind::Correction),
            ("womenmingtainjian", "我们明天见", Kind::Correction),
            (
                "jintianwomenquzhangyijichng",
                "今天我们去樟宜机场",
                Kind::Correction,
            ),
            ("woxiangchfian", "我想吃饭", Kind::Correction),
            ("woyaoanzhaungshurufa", "我要安装输入法", Kind::Correction),
        ] {
            let mut s = Session::new(&snap);
            type_in(&mut s, raw);
            let first = &s.candidates[0];
            assert_eq!(
                (first.text.as_str(), first.end, first.kind),
                (phrase, raw.len(), kind),
                "{raw}"
            );
            let result = key(&mut s, Key::Space);
            assert_eq!(result.commit.as_deref(), Some(phrase));
            assert!(!s.composing());
        }
    }

    #[test]
    fn context_disambiguates_places_brands_and_everyday_words() {
        let snap = fixture();
        for (raw, expected) in [
            ("zhangyijichang", "樟宜机场"),
            ("zhangyizhiyan", "仗义执言"),
            ("dahuayinhang", "大华银行"),
            ("shuodahua", "说大话"),
            ("tixian", "体现"),
            ("yinhangtixian", "银行提现"),
        ] {
            let mut s = Session::new(&snap);
            type_in(&mut s, raw);
            assert_eq!(s.candidates[0].text, expected, "{raw}");
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(expected));
        }
    }

    #[test]
    fn name_boundaries_and_original_case() {
        for (raw, first) in [
            ("zaiGitHubxiazai", "在GitHub下载"),
            ("qingyongRustkaifa", "请用Rust开发"),
            ("shengjiSQLbanben", "升级SQL版本"),
            ("xianqidongDockerzaipaoceshi", "先启动Docker再跑测试"),
            ("shiyongmacOSxitong", "使用macOS系统"),
            ("MyVariable", "MyVariable"),
            ("Dockerfile", "Dockerfile"),
            ("HTTPServer", "HTTPServer"),
            ("Rustlang", "Rustlang"),
        ] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, raw);
            assert_eq!(s.candidates[0].text, first, "{raw}");
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(first));
        }
    }

    #[test]
    fn internal_typo_respects_disabled_correction_and_original_input() {
        let raw = "womenmingtainjian";
        for enabled in [true, false] {
            let mut snap = fixture();
            Arc::make_mut(&mut snap.config).correction = enabled;
            let mut s = Session::new(&snap);
            type_in(&mut s, raw);
            assert_eq!(
                s.candidates.iter().any(|c| c.kind == Kind::Correction),
                enabled
            );
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
        let mut s = Session::new(&fixture());
        type_in(&mut s, "womenming'tainjian");
        assert!(
            !s.candidates
                .iter()
                .any(|c| c.kind == Kind::Correction && c.text == "我们明天见")
        );
    }

    #[test]
    fn lock_undo_edit_once() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woqubasha");
        let i = first(&s).iter().position(|&v| v == "我去").unwrap();
        assert!(key(&mut s, Key::Click(i)).commit.is_none());
        assert_eq!(s.preedit(), ("我去basha".into(), 7));
        key(&mut s, Key::Home);
        key(&mut s, Key::Backspace);
        assert_eq!(s.preedit(), ("woqubasha".into(), 4));
        key(&mut s, Key::Click(i));
        key(&mut s, Key::Home);
        key(&mut s, Key::Right);
        key(&mut s, Key::Right);
        type_in(&mut s, "'");
        assert_eq!(s.preedit(), ("我去ba'sha".into(), 5));
        let a = key(&mut s, Key::Space);
        assert_eq!(a.commit.as_deref(), Some("我去巴刹"));
        assert_eq!(a.learned.len(), 2);
        assert!(!key(&mut s, Key::Space).handled);
    }

    #[test]
    fn syllable_break_only_changes_the_unlocked_suffix() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woyaotian");
        let i = first(&s).iter().position(|&v| v == "我要").unwrap();
        assert!(key(&mut s, Key::Click(i)).commit.is_none());
        assert!(first(&s).contains(&"天"));
        key(&mut s, Key::Home);
        key(&mut s, Key::Right);
        key(&mut s, Key::Right);
        type_in(&mut s, "'");
        assert_eq!(s.preedit(), ("我要ti'an".into(), 5));
        assert!(!first(&s).contains(&"天"));
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("我要提案"));
    }

    #[test]
    fn technical_strings() {
        for input in [
            "Dev.Team12@example.org",
            "git-branch",
            "ni-hao@example.org",
            "example.com",
            "https://example.com/a?x=1",
            "https://example.com/a-b?key=value",
            "dev@example.com",
            "v1.33.4+k3s1",
            "V2",
            "/etc/hosts",
            "./src/main.rs",
        ] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, input);
            let a = key(&mut s, Key::Space);
            assert_eq!(a.commit, Some(format!("{input} ")));
            assert!(a.learned.is_empty());
            type_in(&mut s, input);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(input));
        }
        let mut s = Session::new(&fixture());
        for c in "203.0.113.100:8080".chars() {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
    }
    #[test]
    fn port_separator_with_a_shift_chord() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        for c in "203.0.113.100".chars() {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        assert!(!s.handle(Key::ShiftDown, 0, 2000, &snap).handled);
        assert!(!s.handle(Key::Char(':'), 1, 2040, &snap).handled);
        assert!(!s.handle(Key::ShiftUp, 1, 2070, &snap).handled);
        for c in "8080".chars() {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        assert_eq!(s.mode, Mode::Chinese);
        assert!(!key(&mut s, Key::Space).handled);
        key(&mut s, Key::ShiftDown);
        assert_eq!(
            s.handle(Key::Char(':'), 1, 2100, &snap).commit.as_deref(),
            Some("：")
        );
        key(&mut s, Key::ShiftUp);
        assert_eq!(s.mode, Mode::Chinese);
    }
    #[test]
    fn privacy_focus_shift() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "NiHao");
        assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("NiHao"));
        type_in(&mut s, "nihao");
        s.blur();
        assert!(!key(&mut s, Key::Space).handled);
        s.focus(None, None, &fixture());
        assert!(!s.composing());
        s.set_content(true, false);
        assert!(!key(&mut s, Key::Char('a')).handled);
        s.set_content(false, true);
        type_in(&mut s, "nihao");
        assert!(key(&mut s, Key::Space).learned.is_empty());
        key(&mut s, Key::ShiftDown);
        key(&mut s, Key::Char('A'));
        key(&mut s, Key::ShiftUp);
        assert_eq!(s.mode, Mode::Chinese);
        key(&mut s, Key::Escape);
        key(&mut s, Key::ShiftDown);
        key(&mut s, Key::ShiftUp);
        for c in "git status".chars() {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        assert!(!key(&mut s, Key::Enter).handled);
    }
    #[test]
    fn preferences_do_not_propagate_from_prefix_or_suffix_to_sentence() {
        use crate::engine::learning::{Preference, preference_key, word_key};
        let mut snap = fixture();
        let personal = Arc::make_mut(&mut snap.personal);
        let prefs = Arc::make_mut(&mut personal.prefs);
        for (raw, text) in [("ni", "泥"), ("hao", "号")] {
            prefs.insert(
                preference_key("full", raw, &word_key(text, raw)),
                Preference::Pin(0),
            );
        }
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        assert_eq!(first(&s)[0], "泥");
        type_in(&mut s, "hao");
        assert_eq!(first(&s)[0], "你好");
        for _ in 0..3 {
            key(&mut s, Key::Backspace);
        }
        assert_eq!(first(&s)[0], "泥");
        key(&mut s, Key::Escape);
        type_in(&mut s, "hao");
        assert_eq!(first(&s)[0], "号");
    }

    #[test]
    fn shortcut_phrases_preferences_and_privacy() {
        use crate::engine::learning::{Preference, preference_key, word_key};
        let mut snap = fixture();
        let personal = Arc::make_mut(&mut snap.personal);
        Arc::make_mut(&mut personal.prefs).insert(
            preference_key("full", "nihao", &word_key("你好", "ni hao")),
            Preference::Hide,
        );
        Arc::make_mut(&mut personal.prefs).insert(
            preference_key("full", "ni", &word_key("泥", "ni")),
            Preference::Pin(0),
        );
        Arc::make_mut(&mut personal.phrases)
            .insert("qm".into(), vec!["签名一".into(), "签名二".into()]);
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        assert_eq!(first(&s)[0], "泥");
        type_in(&mut s, "hao");
        assert!(s.candidates.iter().all(|x| x.text != "你好"));
        s.set_content(false, true);
        type_in(&mut s, "nihao");
        assert_eq!(first(&s)[0], "你好");
        assert!(key(&mut s, Key::Space).learned.is_empty());
        type_in(&mut s, "qm");
        assert!(!first(&s).contains(&"签名一"));
        s.set_content(false, false);
        type_in(&mut s, "qm");
        assert_eq!(&first(&s)[..2], ["签名一", "签名二"]);
        let result = key(&mut s, Key::Char('2'));
        assert_eq!(result.commit.as_deref(), Some("签名二"));
        assert!(result.learned.is_empty());
    }

    #[test]
    fn held_shortcuts_app_rules_and_snapshot_updates() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        s.handle(Key::ShiftDown, 0, 1, &snap);
        s.handle(Key::ShiftUp, 0, 550, &snap);
        assert_eq!(s.mode, Mode::Chinese);
        for (key, mods) in [('c', 2), ('r', 2), ('V', 3), ('x', 4), ('h', 8)] {
            assert!(!s.handle(Key::Char(key), mods, 1000, &snap).handled);
        }
        type_in(&mut s, "nihao");
        let previous = first(&s).into_iter().map(str::to_owned).collect::<Vec<_>>();
        snap.revision += 1;
        Arc::make_mut(&mut snap.config).page_size = 9;
        s.update(&snap);
        assert_eq!(s.page_size(), 5);
        assert_eq!(first(&s), previous);
        assert_eq!(
            s.handle(Key::Space, 0, 5, &snap).commit.as_deref(),
            Some("你好")
        );
        s.update(&snap);
        assert_eq!(s.page_size(), 9);
        type_in(&mut s, "nihao");
        snap.revision += 1;
        Arc::make_mut(&mut snap.config).privacy = true;
        s.update(&snap);
        assert!(!s.composing());
        let cfg = Arc::make_mut(&mut snap.config);
        cfg.privacy = false;
        cfg.remember = true;
        cfg.developer_preset = true;
        cfg.surrounding = true;
        cfg.apps.insert(
            "editor".into(),
            config::AppRule {
                mode: Some(Mode::Bypass),
                disable_learning: true,
            },
        );
        s.focus(Some("editor".into()), Some(Mode::Chinese), &snap);
        assert!(!key(&mut s, Key::Char('n')).handled);
        s.toggle("mode");
        assert_eq!(s.mode, Mode::Chinese);
        s.focus(Some("code".into()), None, &snap);
        assert_eq!(s.mode, Mode::English);
        s.focus(Some("code".into()), Some(Mode::Chinese), &snap);
        assert_eq!(s.mode, Mode::Chinese);
        snap.revision += 1;
        Arc::make_mut(&mut snap.config).apps.insert(
            "code".into(),
            config::AppRule {
                mode: None,
                disable_learning: true,
            },
        );
        s.update(&snap);
        assert!(s.no_learning);
        assert_eq!(s.mode, Mode::Chinese);
        s.focus(None, Some(Mode::English), &snap);
        assert_eq!(s.mode, Mode::Chinese);
        s.set_context(&"甲".repeat(100));
        assert_eq!(s.context.chars().count(), 64);
        s.set_content(false, true);
        assert!(s.context.is_empty());
        s.set_context("meant to be ignored");
        assert!(s.context.is_empty());
    }

    #[test]
    fn passthrough_never_accepts_surrounding_text() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        assert!(!s.accepts_context());
        Arc::make_mut(&mut snap.config).surrounding = true;
        s.focus(None, None, &snap);
        assert!(s.accepts_context());
        s.set_context("surrounding text");
        Arc::make_mut(&mut snap.config).enabled = false;
        snap.revision += 1;
        s.update(&snap);
        assert!(s.context.is_empty());
        assert!(!s.accepts_context());
        Arc::make_mut(&mut snap.config).enabled = true;
        snap.resources = None;
        snap.revision += 1;
        s.update(&snap);
        assert!(!s.accepts_context());
        s.set_context("no dictionary available");
        assert!(s.context.is_empty());
    }

    #[test]
    fn compact_paging_uses_the_same_pages_and_selection_as_page_keys() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        for c in ['-', '='] {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        type_in(&mut s, "ni");
        let expected = s.candidates[s.page_size()].text.clone();
        for (k, page) in [
            (Key::Char('='), 1),
            (Key::PageUp, 0),
            (Key::PageDown, 1),
            (Key::Char('-'), 0),
            (Key::Char('='), 1),
        ] {
            let result = key(&mut s, k);
            assert!(result.handled && result.commit.is_none());
            assert_eq!(s.page(), page);
            assert_eq!(s.preedit(), ("ni".into(), 2));
        }
        assert!(!s.handle(Key::Char('-'), 2, 2000, &snap).handled);
        assert_eq!(s.page(), 1);
        assert_eq!(key(&mut s, Key::Char('1')).commit, Some(expected));

        type_in(&mut s, "ni");
        s.highlight = s.candidates.len() - 1;
        let last = s.highlight;
        assert!(key(&mut s, Key::Char('=')).commit.is_none());
        assert_eq!(s.highlight, last);
    }

    #[test]
    fn extra_keys_switch_as_a_pair_without_replacing_primary_shortcuts() {
        use config::PageKeys;
        for pair in [PageKeys::Brackets, PageKeys::CommaPeriod, PageKeys::Off] {
            let mut snap = fixture();
            Arc::make_mut(&mut snap.config).page_keys = Some(pair);
            let mut s = Session::new(&snap);
            type_in(&mut s, "ni");
            if let Some((prev, next)) = pair.pair() {
                assert!(key(&mut s, Key::Char(next)).commit.is_none());
                assert_eq!(s.page(), 1);
                assert!(key(&mut s, Key::Char(prev)).commit.is_none());
                assert_eq!(s.page(), 0);
            }
            assert!(key(&mut s, Key::PageDown).handled);
            assert_eq!(s.page(), 1);
            assert!(key(&mut s, Key::PageUp).handled);
            assert_eq!(s.page(), 0);
            assert_eq!(key(&mut s, Key::Char('=')).commit.as_deref(), Some("你="));
        }
    }

    #[test]
    fn punctuation_paging_preserves_first_page_commas_and_addresses() {
        let mut snap = fixture();
        let cfg = Arc::make_mut(&mut snap.config);
        cfg.page_keys = Some(config::PageKeys::CommaPeriod);
        cfg.page_size = 3;
        let mut s = Session::new(&snap);
        type_in(&mut s, "nh");
        let expected = s.candidates[s.page_size()].text.clone();
        assert!(key(&mut s, Key::Char('.')).commit.is_none());
        assert_eq!(s.page(), 1);
        assert_eq!(key(&mut s, Key::Char('1')).commit, Some(expected));
        key(&mut s, Key::Escape);
        type_in(&mut s, "ni");
        assert_eq!(key(&mut s, Key::Char(',')).commit.as_deref(), Some("你，"));
        for raw in [
            "example.com",
            "foo.dev",
            "Dev.Team12@example.org",
            "dev@example.com",
            "https://example.com/a-b?x=y",
        ] {
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
    }

    #[test]
    fn explicit_paging_replaces_compact_defaults() {
        let mut snap = fixture();
        let map = &mut Arc::make_mut(&mut snap.config).shortcuts;
        map.insert("page_up".into(), "Off".into());
        map.insert("page_down".into(), "]".into());
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        assert!(key(&mut s, Key::Char(']')).handled);
        assert_eq!(s.page(), 1);
        type_in(&mut s, "-test");
        assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("ni-test"));
        type_in(&mut s, "ni");
        assert_eq!(key(&mut s, Key::Char('=')).commit.as_deref(), Some("你="));
    }

    #[test]
    fn configured_paging_does_not_consume_idle_keys_or_panel_actions() {
        let mut snap = fixture();
        let c = Arc::make_mut(&mut snap.config);
        c.shortcuts.insert("page_up".into(), "Off".into());
        c.shortcuts.insert("page_down".into(), "=".into());
        let mut s = Session::new(&snap);
        assert!(!key(&mut s, Key::Char('=')).handled);
        type_in(&mut s, "ni");
        assert!(!key(&mut s, Key::PageDown).handled);
        assert_eq!(s.page(), 0);
        assert!(key(&mut s, Key::Char('=')).handled);
        assert_eq!(s.page(), 1);
        assert!(!key(&mut s, Key::PageUp).handled);
        assert!(key(&mut s, Key::PanelPageUp).handled);
        assert_eq!(s.page(), 0);
        key(&mut s, Key::PanelPageDown);
        assert_eq!(s.page(), 1);
        key(&mut s, Key::Escape);
        type_in(&mut s, "https://example.com/?x=y");
        assert_eq!(
            key(&mut s, Key::Enter).commit.as_deref(),
            Some("https://example.com/?x=y")
        );
    }

    #[test]
    fn width_shortcut_does_not_trigger_shift_or_change_defaults() {
        let mut snap = fixture();
        Arc::make_mut(&mut snap.config)
            .shortcuts
            .insert("full_width".into(), "Shift+Space".into());
        let mut s = Session::new(&snap);
        s.handle(Key::ShiftDown, 0, 20, &snap);
        assert!(s.handle(Key::Space, 1, 40, &snap).mode_changed);
        s.handle(Key::ShiftUp, 1, 80, &snap);
        assert_eq!(s.mode, Mode::Chinese);
        assert!(s.full_width && !s.config().full_width);
        assert_eq!(key(&mut s, Key::Char('1')).commit.as_deref(), Some("１"));
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("　"));
        type_in(&mut s, "ni");
        assert!(key(&mut s, Key::Space).commit.is_some());
        s.focus(None, None, &snap);
        assert!(!s.full_width);
    }

    #[test]
    fn punctuation_navigation_and_completion() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "nihao");
        assert_eq!(
            key(&mut s, Key::Char(',')).commit.as_deref(),
            Some("你好，")
        );
        type_in(&mut s, "ni");
        let n = s.candidates.len();
        assert!(n > s.page_size());
        key(&mut s, Key::Char('9'));
        assert_eq!(s.highlight, 0);
        key(&mut s, Key::PageUp);
        assert_eq!(s.highlight, 0);
        key(&mut s, Key::PageDown);
        let expected = s.candidates[5].text.clone();
        assert_eq!(key(&mut s, Key::Char('1')).commit, Some(expected));
        type_in(&mut s, "nihao");
        key(&mut s, Key::Home);
        key(&mut s, Key::Delete);
        assert_eq!(s.preedit(), ("ihao".to_string(), 0));
        key(&mut s, Key::End);
        assert_eq!(s.preedit().1, 4);
        key(&mut s, Key::Escape);
        Arc::make_mut(&mut snap.config).completion = true;
        snap.resources = Some(Arc::new(
            crate::engine::Resources::load(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
                &snap.config,
            )
            .unwrap(),
        ));
        s.update(&snap);
        type_in(&mut s, "nih");
        let i = s
            .candidates
            .iter()
            .position(|c| c.kind == Kind::Completion)
            .unwrap();
        let expected = s.candidates[i].text.clone();
        let before = s.preedit();
        assert_eq!(s.confirm(i, "", 0, false).commit, None);
        assert_eq!(s.preedit(), before);
        s.highlight = i;
        let choice = i % s.page_size();
        assert_eq!(key(&mut s, Key::Click(choice)).commit, Some(expected));
    }

    #[test]
    fn punctuation_after_commit_and_explicit_separator_unlock() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "nihao");
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你好"));
        assert_eq!(key(&mut s, Key::Char('.')).commit.as_deref(), Some("。"));
        type_in(&mut s, "ni'hao");
        let index = s
            .candidates
            .iter()
            .position(|c| c.text == "你" && c.end == 2)
            .unwrap();
        s.highlight = index;
        assert!(key(&mut s, Key::Space).commit.is_none());
        assert_eq!(s.preedit().0, "你hao");
        assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("ni'hao"));
        type_in(&mut s, "ni'hao");
        s.highlight = index;
        key(&mut s, Key::Space);
        key(&mut s, Key::Home);
        key(&mut s, Key::Backspace);
        assert_eq!(s.preedit().0, "ni'hao");
    }

    #[test]
    fn spelling_and_word_specific_traditional_output() {
        let mut snap = fixture();
        let cfg = Arc::make_mut(&mut snap.config);
        cfg.traditional = true;
        cfg.spellings.insert("q7".into(), "Quills7".into());
        let mut s = Session::new(&snap);
        for (input, expected) in [
            ("q7", "Quills7"),
            ("toufa", "頭髮"),
            ("fazhan", "發展"),
            ("huanghou", "皇后"),
            ("yihou", "以後"),
        ] {
            type_in(&mut s, input);
            assert_eq!(first(&s)[0], expected);
            if input == "q7" {
                assert!(first(&s).contains(&input));
            }
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(expected));
        }
    }

    #[test]
    fn double_pinyin_and_literal_triggers() {
        use crate::engine::{
            Resources,
            dictionary::{Entry, Lexicon},
            pinyin,
        };
        let entries = [
            Entry {
                text: "你好",
                py: "ni hao",
                traditional: "",
                weight: 100,
            },
            Entry {
                text: "巴士",
                py: "ba shi",
                traditional: "",
                weight: 100,
            },
        ];
        for scheme in [
            Scheme::Xiaohe,
            Scheme::Ziranma,
            Scheme::Microsoft,
            Scheme::Custom,
        ] {
            let mut cfg = config::Config {
                scheme,
                ..Default::default()
            };
            if scheme == Scheme::Custom {
                cfg.keymap.insert("hao".into(), "oz".into());
                cfg.validate().unwrap();
            }
            let res = Resources {
                base: Lexicon::personal(&entries, &cfg).unwrap(),
                developer: None,
                domains: vec![],
                model: Arc::default(),
                reranker: None,
            };
            let mut snap = Snapshot::new(cfg, Some(res));
            Arc::make_mut(&mut Arc::make_mut(&mut snap.personal).phrases)
                .insert("qmd".into(), vec!["签名档".into()]);
            let mut s = Session::new(&snap);
            for entry in entries {
                let code: String = entry
                    .py
                    .split(' ')
                    .map(|py| pinyin::double(py, &snap.config))
                    .collect();
                type_in(&mut s, &code);
                assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(entry.text));
            }
            type_in(&mut s, "qmd");
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("签名档"));
        }
    }

    #[test]
    fn learned_rank_after_five_commits() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        let target = s.candidates[3].text.clone();
        for _ in 0..5 {
            let index = s.candidates.iter().position(|v| v.text == target).unwrap();
            let result = key(&mut s, Key::Click(index));
            Arc::make_mut(&mut snap.personal).learn(&result.learned, 2);
            s.update(&snap);
            type_in(&mut s, "ni");
        }
        assert!(first(&s)[..3].contains(&target.as_str()));
    }
}
