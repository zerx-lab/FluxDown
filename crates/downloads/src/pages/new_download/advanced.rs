//! 「高级选项」折叠区：线程数、代理、请求身份（UA / 来源页 / Cookie / 请求头 / HTTP 认证）、
//! 校验和与 TLS。默认折叠，折叠行摘要列出与默认值不同的项（含捕获 / aria2c 带入的值）。

use std::rc::Rc;

use fluxdown_ui_components::{
    ControlExt as _, FluxIcon, IconControlExt as _, field_hint, form, form_field, form_gap,
    form_row, option_group,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Icon,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};

use super::NewDownloadView;
use crate::{
    components::threads_risk::threads_risk_callout,
    model::new_download::{
        HASH_ALGORITHMS, ProxyChoice, THREAD_PRESETS, ThreadChoice, UA_PRESETS, ua_preset_keys,
    },
};

/// 线程数选「自定义」时下拉收窄到的定宽（只需容纳「自定义」），右侧输入框吃满剩余宽度。
const CUSTOM_THREADS_DROPDOWN_WIDTH: f32 = 104.;
/// 预设下拉（UA、校验算法）定宽，右侧输入框吃满剩余宽度。
const PRESET_DROPDOWN_WIDTH: f32 = 140.;
/// 请求头名称列宽。
const HEADER_NAME_WIDTH: f32 = 168.;
/// 折叠行「已设置」圆点直径。
const CUSTOMIZED_DOT: f32 = 6.;

impl NewDownloadView {
    /// 线程数：下拉铺满字段；选「自定义」时下拉收窄定宽，右侧数字输入吃满剩余宽度。
    fn render_threads(&self, cx: &mut Context<Self>) -> Div {
        let spacing = active_theme(cx).tokens().spacing;
        let mut options = vec![(ThreadChoice::Auto, self.strings.threads_auto.clone(), false)];
        options.extend(THREAD_PRESETS.iter().map(|value| {
            (
                ThreadChoice::Preset(*value),
                self.threads_label(ThreadChoice::Preset(*value)),
                false,
            )
        }));
        options.push((
            ThreadChoice::Custom,
            self.strings.threads_custom.clone(),
            false,
        ));
        let dropdown = self.dropdown(
            "new-download-threads",
            None,
            self.threads,
            options,
            |this, choice, window, cx| this.set_threads(choice, window, cx),
            cx,
        );
        let custom = self.threads == ThreadChoice::Custom;
        let dropdown_slot = if custom {
            div()
                .flex_none()
                .w(active_theme(cx).text_extent(CUSTOM_THREADS_DROPDOWN_WIDTH))
        } else {
            div().flex_1().min_w_0()
        };
        let control = h_flex()
            .w_full()
            .gap(spacing.sm)
            .child(dropdown_slot.child(dropdown))
            .when(custom, |this| {
                this.child(
                    Input::new(&self.custom_threads)
                        .control(cx)
                        .flex_1()
                        .min_w_0(),
                )
            });
        form_field(self.strings.threads.clone(), control, None, cx)
    }

    fn render_http_auth(&self, cx: &mut Context<Self>) -> Div {
        form_field(
            self.strings.http_auth.clone(),
            form_row(
                [
                    Input::new(&self.http_user)
                        .control(cx)
                        .w_full()
                        .into_any_element(),
                    Input::new(&self.http_password)
                        .control(cx)
                        .mask_toggle()
                        .w_full()
                        .into_any_element(),
                ],
                cx,
            ),
            Some(if self.uses_browser_auth() {
                self.strings.capture_auth_hint.clone()
            } else {
                self.strings.http_auth_desc.clone()
            }),
            cx,
        )
    }

    fn render_proxy(&self, cx: &mut Context<Self>) -> Div {
        let spacing = active_theme(cx).tokens().spacing;
        let manual = self.context.manual_proxy_url.clone();
        let options = ProxyChoice::ALL
            .into_iter()
            .map(|choice| {
                let (label, disabled) = match choice {
                    ProxyChoice::GlobalManual if manual.is_empty() => (
                        SharedString::from(format!(
                            "{}（{}）",
                            self.proxy_label(choice),
                            self.strings.proxy_not_configured
                        )),
                        true,
                    ),
                    ProxyChoice::GlobalManual => (
                        SharedString::from(format!("{} · {manual}", self.proxy_label(choice))),
                        false,
                    ),
                    _ => (self.proxy_label(choice), false),
                };
                (choice, label, disabled)
            })
            .collect();
        let dropdown = self.dropdown(
            "new-download-proxy",
            None,
            self.proxy_choice,
            options,
            |this, choice, _, cx| {
                this.proxy_choice = choice;
                cx.notify();
            },
            cx,
        );
        let control = v_flex()
            .w_full()
            .gap(spacing.sm)
            .child(dropdown)
            .when(self.proxy_choice == ProxyChoice::Custom, |this| {
                this.child(Input::new(&self.custom_proxy).control(cx).w_full())
            });
        form_field(
            self.strings.proxy.clone(),
            control,
            Some(self.strings.proxy_desc.clone()),
            cx,
        )
    }

    /// 预设下拉 + 同行输入框（UA、校验和）：下拉定宽，输入框吃满剩余宽度。
    fn preset_with_input(preset: AnyElement, input: &Entity<InputState>, cx: &App) -> Div {
        let spacing = active_theme(cx).tokens().spacing;
        h_flex().w_full().gap(spacing.sm).child(preset).child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).control(cx).w_full()),
        )
    }

    fn render_user_agent(&self, cx: &mut Context<Self>) -> Div {
        let mut options: Vec<(String, SharedString, bool)> = ua_preset_keys()
            .map(|key| (key.to_owned(), self.ua_label(key), false))
            .collect();
        options.extend(
            self.context
                .user_agent_presets
                .iter()
                .enumerate()
                .map(|(index, preset)| {
                    (format!("saved:{index}"), preset.name.clone().into(), false)
                }),
        );
        let preset = self.dropdown(
            "new-download-ua-preset",
            Some(active_theme(cx).text_extent(PRESET_DROPDOWN_WIDTH)),
            self.ua_preset.clone(),
            options,
            |this, key, window, cx| this.set_ua_preset(key, window, cx),
            cx,
        );
        let value = self.user_agent.read(cx).value().trim().to_owned();
        let known = UA_PRESETS.iter().any(|(_, builtin)| *builtin == value)
            || self
                .context
                .user_agent_presets
                .iter()
                .any(|preset| preset.value == value);
        let control = h_flex().w_full().gap(active_theme(cx).tokens().spacing.sm)
            .child(preset)
            .child(div().flex_1().min_w_0().child(Input::new(&self.user_agent).control(cx).w_full()))
            .when(!value.is_empty() && !known, |row| {
                let presets = self.context.user_agent_presets.clone();
                let translator = self.translator.read(cx).clone();
                let port = self.port.clone();
                let this = cx.weak_entity();
                let user_agent = self.user_agent.clone();
                row.child(Button::new("new-download-save-ua-preset").label(translator.text("userAgentSavePreset")).control(cx)
                    .on_click(move |_, window, cx| {
                        let weak = this.clone();
                        let input = user_agent.clone();
                        let on_saved = Rc::new(move |preset: fluxdown_protocol::user_agent_presets::UserAgentPreset, window: &mut Window, cx: &mut App| {
                            let value = preset.value.clone();
                            let Ok(()) = weak.update(cx, |this, cx| {
                                let index = this.context.user_agent_presets.iter()
                                    .position(|saved| saved.value == preset.value)
                                    .unwrap_or_else(|| {
                                        this.context.user_agent_presets.push(preset);
                                        this.context.user_agent_presets.len() - 1
                                    });
                                this.ua_preset = format!("saved:{index}");
                                cx.notify();
                            }) else { return; };
                            input.update(cx, |input, cx| input.set_value(value, window, cx));
                        });
                        crate::pages::user_agent_presets::open_save_dialog(
                            value.clone(), presets.clone(), translator.clone(), port.clone(), on_saved, window, cx,
                        );
                    }))
            });
        form_field(
            self.strings.user_agent.clone(),
            control,
            Some(self.strings.user_agent_desc.clone()),
            cx,
        )
    }

    fn render_cookie(&self, cx: &mut Context<Self>) -> Div {
        form_field(
            self.strings.cookie.clone(),
            Self::textarea(&self.cookie, px(72.), 3., cx),
            Some(self.strings.cookie_desc.clone()),
            cx,
        )
    }

    fn render_referrer(&self, cx: &mut Context<Self>) -> Div {
        form_field(
            self.strings.referrer.clone(),
            Input::new(&self.referrer).control(cx).w_full(),
            Some(self.strings.referrer_desc.clone()),
            cx,
        )
    }

    fn render_checksum(&self, cx: &mut Context<Self>) -> Div {
        let options = HASH_ALGORITHMS
            .iter()
            .map(|algorithm| (*algorithm, SharedString::from(*algorithm), false))
            .collect();
        let preset = self.dropdown(
            "new-download-hash-algorithm",
            Some(active_theme(cx).text_extent(PRESET_DROPDOWN_WIDTH)),
            self.hash_algorithm,
            options,
            |this, algorithm, _, cx| {
                this.hash_algorithm = algorithm;
                cx.notify();
            },
            cx,
        );
        form_field(
            self.strings.checksum.clone(),
            Self::preset_with_input(preset, &self.checksum, cx),
            Some(self.strings.checksum_desc.clone()),
            cx,
        )
    }

    /// 自定义请求头：每行「名称 | 值 | 删除」，末尾「添加请求头」。
    fn render_headers(&self, cx: &mut Context<Self>) -> Div {
        let spacing = active_theme(cx).tokens().spacing;
        let mut rows = v_flex().w_full().gap(spacing.sm);
        for row in &self.headers {
            let row_id = row.id;
            rows = rows.child(
                h_flex()
                    .w_full()
                    .gap(spacing.sm)
                    .child(
                        div()
                            .flex_none()
                            .w(active_theme(cx).text_extent(HEADER_NAME_WIDTH))
                            .child(Input::new(&row.key).control(cx).w_full()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&row.value).control(cx).w_full()),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "new-download-header-remove-{row_id}"
                        )))
                        .ghost()
                        .icon(FluxIcon::X)
                        .control_icon(cx)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.headers.retain(|row| row.id != row_id);
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        rows = rows.child(
            h_flex().child(
                Button::new("new-download-header-add")
                    .outline()
                    .icon(FluxIcon::Plus)
                    .label(self.strings.add_header.clone())
                    .control(cx)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_header_row(window, cx);
                    })),
            ),
        );
        form_field(
            self.strings.headers.clone(),
            rows,
            Some(self.strings.headers_desc.clone()),
            cx,
        )
    }

    /// 折叠行摘要：与表单默认值不同的高级项（捕获 / aria2c 带入的值也算），按展开后的顺序。
    fn customized_options<'a>(&'a self, cx: &App) -> Vec<&'a str> {
        let filled = |input: &Entity<InputState>| !input.read(cx).value().trim().is_empty();
        let auth = !self.is_batch()
            && !self.all_magnet()
            && (filled(&self.http_user) || !self.http_password.read(cx).value().is_empty());
        let strings = &self.strings;
        // 离线下载只显示请求身份项：线程 / 代理 / 校验和 / TLS 不适用，即使有残留值也不列出。
        let local = !self.offline;
        [
            (
                local
                    && self.recording_url.is_none()
                    && !self.all_magnet()
                    && self.segments(cx) != self.context.segments,
                &strings.threads,
            ),
            (
                local && self.proxy_choice != ProxyChoice::FollowGlobal,
                &strings.proxy,
            ),
            (filled(&self.user_agent), &strings.user_agent),
            (filled(&self.referrer), &strings.referrer),
            (
                !self.cookie.read(cx).value().trim().is_empty(),
                &strings.cookie,
            ),
            (
                self.headers.iter().any(|row| filled(&row.key)),
                &strings.headers,
            ),
            (auth, &strings.http_auth),
            (local && filled(&self.checksum), &strings.checksum),
            (local && self.ignore_tls_errors, &strings.ignore_tls),
        ]
        .into_iter()
        .filter_map(|(set, label)| set.then_some(label.as_ref()))
        .collect()
    }

    /// 折叠行：图标 + 标题 + 已设置项摘要（有改动时带强调色圆点）+ 展开箭头，整行可点。
    fn render_disclosure(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let open = self.advanced_open;
        let summary = if open {
            String::new()
        } else {
            self.customized_options(cx).join(" · ")
        };
        let hover = extended.colors.row_hover;
        h_flex()
            .id("new-download-advanced-toggle")
            // 负外边距让悬停底色外扩，文字仍与上方字段左对齐。
            .mx(-tokens.spacing.sm)
            .px(tokens.spacing.sm)
            .py(tokens.spacing.xs + tokens.spacing.xxs)
            .gap(tokens.spacing.sm)
            .items_center()
            .rounded(tokens.radius.md)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .child(
                Icon::new(FluxIcon::SlidersHorizontal)
                    .size(extended.icon.md)
                    .text_color(extended.colors.text_tertiary),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(tokens.typography.sm.size)
                    .line_height(tokens.typography.sm.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.colors.foreground)
                    .child(self.strings.advanced.clone()),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .items_center()
                    .gap(tokens.spacing.xs)
                    .when(!summary.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .size(px(CUSTOMIZED_DOT))
                                .rounded_full()
                                .bg(tokens.colors.primary),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(tokens.typography.xs.size)
                                .line_height(tokens.typography.xs.line_height)
                                .text_color(tokens.colors.muted_foreground)
                                .child(SharedString::from(summary)),
                        )
                    }),
            )
            .child(
                Icon::new(if open {
                    FluxIcon::ChevronDown
                } else {
                    FluxIcon::ChevronRight
                })
                .size(extended.icon.md)
                .text_color(extended.colors.text_tertiary),
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.advanced_open = !this.advanced_open;
                cx.notify();
            }))
    }

    /// 连接（线程数 | 代理，全磁力时只有代理）→ 请求身份 → 校验和 → 开关组。
    fn render_connection(&self, cx: &mut Context<Self>) -> Div {
        let proxy = self.render_proxy(cx);
        if self.recording_url.is_some() || self.all_magnet() {
            return proxy;
        }
        let risk = threads_risk_callout(
            "new-download-threads-risk",
            i64::from(self.segments(cx)),
            self.translator.read(cx),
        );
        v_flex()
            .w_full()
            .child(form_row(
                [
                    self.render_threads(cx).into_any_element(),
                    proxy.into_any_element(),
                ],
                cx,
            ))
            .child(risk)
    }

    /// 「高级选项」：默认折叠；本机目标与云端离线下载显示（设备下发只带链接 / 文件名 / 目录，
    /// 离线下载只带请求身份）。顶部一条 hairline 把它与上方常用字段分开。
    pub(super) fn render_advanced(&self, cx: &mut Context<Self>) -> Div {
        let theme = active_theme(cx);
        let hairline = theme.extended().colors.hairline;
        let stroke = theme.extended().stroke.thin;
        let pad = theme.tokens().spacing.sm;
        let section = v_flex()
            .w_full()
            .gap(form_gap(cx))
            .pt(pad)
            .border_t(stroke)
            .border_color(hairline)
            .child(self.render_disclosure(cx))
            .when(self.offline, |this| {
                this.child(field_hint(self.strings.offline_request_hint.clone(), cx))
            });
        if !self.advanced_open {
            return section;
        }
        let show_auth = !self.is_batch() && !self.all_magnet();
        if self.offline {
            // 离线下载：只有云端取源用得上的请求身份；线程 / 代理 / 校验和 / TLS 不适用。
            let mut fields = form(cx)
                .child(self.render_user_agent(cx))
                .child(self.render_referrer(cx))
                .child(self.render_cookie(cx))
                .child(self.render_headers(cx));
            if show_auth {
                fields = fields.child(self.render_http_auth(cx));
            }
            return section.child(fields);
        }
        let mut options = Vec::with_capacity(2);
        if show_auth {
            options.push(self.toggle(
                "new-download-save-site-auth",
                self.strings.http_auth_save.clone(),
                None,
                self.save_site_auth,
                |this, checked| this.save_site_auth = checked,
                cx,
            ));
        }
        options.push(self.toggle(
            "new-download-ignore-tls",
            self.strings.ignore_tls.clone(),
            Some(self.strings.ignore_tls_desc.clone()),
            self.ignore_tls_errors,
            |this, checked| this.ignore_tls_errors = checked,
            cx,
        ));
        let mut fields = form(cx)
            .child(self.render_connection(cx))
            .child(self.render_user_agent(cx))
            .child(self.render_referrer(cx))
            .child(self.render_cookie(cx))
            .child(self.render_headers(cx));
        if show_auth {
            fields = fields.child(self.render_http_auth(cx));
        }
        section.child(
            fields
                .when(self.recording_url.is_none(), |fields| {
                    fields.child(self.render_checksum(cx))
                })
                .child(option_group(options, cx)),
        )
    }
}
