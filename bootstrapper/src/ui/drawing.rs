use super::*;
impl AppState {
    pub(super) fn discard_target(&mut self) {
        self.gfx.brushes = None;
        self.gfx.target = None;
    }

    pub(super) fn paint(&mut self) {
        if self.minimized {
            return;
        }
        let active = self.step_animations();
        if self.render() {
            if self.draw_failures != 0 {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_REBUILD);
                }
                self.draw_failures = 0;
            }
            if active && !self.timer_running {
                self.ensure_animating();
            }
            self.stop_timer_if_idle(active);
        } else {
            self.discard_target();
            self.stop_timer_if_idle(false);
            self.draw_failures = self.draw_failures.saturating_add(1);
            if let Some(&delay) = [16, 50, 150, 400].get(usize::from(self.draw_failures - 1)) {
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_REBUILD, delay, None);
                }
            }
        }
    }

    pub(super) fn render(&mut self) -> bool {
        self.layout_buttons();
        let pal = self.palette;
        let dpi = self.dpi;
        let hwnd = self.hwnd;
        let elapsed = self.anim_start.elapsed().as_secs_f32();
        let phase_t = if self.motion {
            ease_out_cubic(self.anim.phase_change_at.elapsed().as_secs_f32() / 0.24)
        } else {
            1.0
        };
        let done_elapsed = self.anim.done_at.map(|at| at.elapsed().as_secs_f32());
        let done_t = match (self.motion, done_elapsed) {
            (true, Some(e)) => ease_out_cubic(e / 0.36),
            (false, Some(_)) => 1.0,
            _ => 0.0,
        };
        let enter_t = if self.motion {
            ease_out_cubic(((elapsed - 0.06) / 0.24).max(0.0))
        } else {
            1.0
        };
        let footer_t = self.anim.footer_t;
        let strip_t = self.anim.strip_t;
        let bar_t = self.anim.bar_t;
        let panel_h_anim = self.anim.panel_h;
        let source_pos = self.anim.source_pos;
        let hover = self.anim.hover;
        let press = self.anim.press;
        let display_progress = self.anim.display_progress;

        let (title, subtitle, pct_text, _, indeterminate) = self.describe_state();
        let buttons = self.buttons.clone();
        let phase_clone = self.phase.clone();
        let is_ready = self.is_ready();
        let is_error = self.is_error_or_cancelled();
        let is_done = self.is_done_visual();
        let is_checking = matches!(self.phase, Phase::Checking);
        let low_integrity = self.low_integrity;
        let motion = self.motion;
        let win10_border = windows_build() < 22000;

        if self.gfx.ensure_resources(hwnd, dpi, pal).is_err() {
            return false;
        }
        let (Some(target), Some(br)) = (self.gfx.target.as_ref(), self.gfx.brushes.as_ref()) else {
            return false;
        };

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&pal.canvas));

            // Titlebar (40px, seamless canvas background)
            let s = 16.0 / 128.0;
            target.SetTransform(&Matrix3x2 {
                M11: s,
                M12: 0.0,
                M21: 0.0,
                M22: s,
                M31: 15.0,
                M32: 12.0,
            });
            target.FillGeometry(&self.gfx.logo, &br.accent, None);
            target.SetTransform(&Matrix3x2::identity());

            let caption = wide("Glide-Dock 安装程序");
            target.DrawText(
                &caption[..caption.len() - 1],
                &self.gfx.fmt_caption,
                &rect(41.0, 4.0, WINDOW_W_DIP - 56.0, 36.0),
                &br.text,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Close button (smooth hover/press fade + subtle press dip)
            if let Some(close_btn) = buttons.iter().find(|b| b.id == HitId::Close) {
                let h = hover[HitId::Close.index()];
                let p = press[HitId::Close.index()];
                if h > 0.005 {
                    let bg = lerp_color(
                        color(0xc42b1c, 0.0),
                        lerp_color(pal.close_hover, pal.close_pressed, p),
                        h,
                    );
                    target.FillRoundedRectangle(
                        &rrect(
                            close_btn.bounds.left,
                            close_btn.bounds.top,
                            close_btn.bounds.right,
                            close_btn.bounds.bottom,
                            4.0,
                        ),
                        br.set_dynamic(bg),
                    );
                }
                let x_col = lerp_color(pal.text, color(0xffffff, 1.0), h);
                let cx = (close_btn.bounds.left + close_btn.bounds.right) / 2.0;
                let cy = (close_btn.bounds.top + close_btn.bounds.bottom) / 2.0 + p * 0.6;
                let d = 4.5 * (1.0 - p * 0.08);
                let bc = br.set_dynamic(x_col);
                target.DrawLine(
                    pt(cx - d, cy - d),
                    pt(cx + d, cy + d),
                    bc,
                    1.1,
                    Some(&self.gfx.stroke_round),
                );
                target.DrawLine(
                    pt(cx + d, cy - d),
                    pt(cx - d, cy + d),
                    bc,
                    1.1,
                    Some(&self.gfx.stroke_round),
                );
            }

            // Smoothly centered OperationStage (tracks interpolated footer height and panel height!)
            let body_top = TITLEBAR_H_DIP;
            let body_bottom = WINDOW_H_DIP - FOOTER_H_DIP * footer_t;
            let stage_h = 112.0 + panel_h_anim;
            let stage_x = (WINDOW_W_DIP - STAGE_W_DIP) / 2.0;
            let enter_offset = if motion { 10.0 * (1.0 - enter_t) } else { 0.0 };
            let stage_y = body_top + ((body_bottom - body_top) - stage_h) / 2.0 + enter_offset;

            // 64x64 emblem box (becomes subtle rounded card + check badge on launch)
            let box_x = stage_x + (STAGE_W_DIP - 64.0) / 2.0;
            let box_y = stage_y;
            if done_t > 0.01 {
                br.subtle.SetOpacity(done_t * enter_t);
                target.FillRoundedRectangle(
                    &rrect(box_x, box_y, box_x + 64.0, box_y + 64.0, 16.0),
                    &br.subtle,
                );
                br.subtle.SetOpacity(1.0);
                let border_col =
                    color(if pal.dark { 0x2c2c2c } else { 0xe8e8e8 }, done_t * enter_t);
                target.DrawRoundedRectangle(
                    &rrect(box_x + 0.5, box_y + 0.5, box_x + 63.5, box_y + 63.5, 16.0),
                    br.set_dynamic(border_col),
                    1.0,
                    None,
                );
            }

            // One-shot accent ripple on completion
            if motion
                && let Some(e) = done_elapsed
                && e < 0.64
            {
                let rt = ease_out_cubic(((e - 0.09) / 0.54).max(0.0));
                let scale = 0.92 + (1.5 - 0.92) * rt;
                let half = 32.0 * scale;
                let cx = box_x + 32.0;
                let cy = box_y + 32.0;
                let alpha = 0.55 * (1.0 - ((e - 0.09) / 0.52).clamp(0.0, 1.0));
                if alpha > 0.01 {
                    br.accent.SetOpacity(alpha);
                    target.DrawRoundedRectangle(
                        &rrect(cx - half, cy - half, cx + half, cy + half, 18.0 * scale),
                        &br.accent,
                        2.0,
                        None,
                    );
                    br.accent.SetOpacity(1.0);
                }
            }

            // BrandMark (gentle breathing pulse during metadata check; shrinks 64 -> 32 on launch)
            let breathe = if motion && is_checking {
                0.5 + 0.5 * ((elapsed * 2.0 * PI / 1.8).sin())
            } else {
                1.0
            };
            let mark_size = (64.0 - 32.0 * done_t)
                * if is_checking && motion {
                    0.96 + 0.04 * breathe
                } else {
                    1.0
                };
            let mark_x = box_x + (64.0 - mark_size) / 2.0;
            let mark_y = box_y + (64.0 - mark_size) / 2.0;
            let mark_opacity = enter_t
                * if is_checking && motion {
                    0.84 + 0.16 * breathe
                } else {
                    1.0
                };
            let mark_brush = if is_error { &br.error } else { &br.accent };
            mark_brush.SetOpacity(mark_opacity);
            let ms = mark_size / 128.0;
            target.SetTransform(&Matrix3x2 {
                M11: ms,
                M12: 0.0,
                M21: 0.0,
                M22: ms,
                M31: mark_x,
                M32: mark_y,
            });
            target.FillGeometry(&self.gfx.logo, mark_brush, None);
            target.SetTransform(&Matrix3x2::identity());
            mark_brush.SetOpacity(1.0);

            // Corner completion check badge with spring overshoot (matches cubic-bezier(0.34, 1.56, 0.64, 1))
            if done_t > 0.16 {
                let raw_bt = ((done_t - 0.16) / 0.84).clamp(0.0, 1.0);
                let badge_scale = 0.5 + 0.5 * ease_out_back(raw_bt);
                let badge_r = 12.0 * badge_scale;
                let cx = box_x + 60.0;
                let cy = box_y + 60.0;
                br.accent.SetOpacity(raw_bt);
                br.canvas.SetOpacity(raw_bt);
                target.FillRoundedRectangle(
                    &rrect(
                        cx - badge_r,
                        cy - badge_r,
                        cx + badge_r,
                        cy + badge_r,
                        badge_r,
                    ),
                    &br.accent,
                );
                target.DrawRoundedRectangle(
                    &rrect(
                        cx - badge_r,
                        cy - badge_r,
                        cx + badge_r,
                        cy + badge_r,
                        badge_r,
                    ),
                    &br.canvas,
                    2.0,
                    None,
                );
                let cs = badge_r / 12.0;
                target.DrawLine(
                    pt(cx - 3.5 * cs, cy + 0.1 * cs),
                    pt(cx - 0.6 * cs, cy + 3.0 * cs),
                    &br.canvas,
                    1.7 * cs,
                    Some(&self.gfx.stroke_round),
                );
                target.DrawLine(
                    pt(cx - 0.6 * cs, cy + 3.0 * cs),
                    pt(cx + 4.3 * cs, cy - 2.6 * cs),
                    &br.canvas,
                    1.7 * cs,
                    Some(&self.gfx.stroke_round),
                );
                br.accent.SetOpacity(1.0);
                br.canvas.SetOpacity(1.0);
            }

            // Centered 24px Title (gentle vertical glide on phase change)
            let text_slide = if motion { 8.0 * (1.0 - phase_t) } else { 0.0 };
            let text_alpha = enter_t * phase_t;
            br.text.SetOpacity(text_alpha);
            let t = wide(&title);
            target.DrawText(
                &t[..t.len() - 1],
                &self.gfx.fmt_title,
                &rect(
                    stage_x - 40.0,
                    stage_y + 80.0 + text_slide,
                    stage_x + STAGE_W_DIP + 40.0,
                    stage_y + 112.0 + text_slide,
                ),
                &br.text,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            br.text.SetOpacity(1.0);

            // Subtitle / error body
            let panel_y = stage_y + 112.0;
            let sub_alpha = if is_done {
                (1.0 - done_t).max(0.0) * text_alpha
            } else {
                text_alpha
            };
            if is_error {
                br.subtitle.SetOpacity(sub_alpha);
                let s = wide(&subtitle);
                target.DrawText(
                    &s[..s.len() - 1],
                    &self.gfx.fmt_error_body,
                    &rect(
                        (WINDOW_W_DIP - 420.0) / 2.0,
                        panel_y + 4.0 + text_slide * 0.5,
                        (WINDOW_W_DIP + 420.0) / 2.0,
                        panel_y + 76.0 + text_slide * 0.5,
                    ),
                    &br.subtitle,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                br.subtitle.SetOpacity(1.0);
            } else if !subtitle.is_empty() && sub_alpha > 0.01 {
                br.subtitle.SetOpacity(sub_alpha);
                let s = wide(&subtitle);
                target.DrawText(
                    &s[..s.len() - 1],
                    &self.gfx.fmt_subtitle,
                    &rect(
                        stage_x - 36.0,
                        panel_y + 8.0 + text_slide * 0.5,
                        stage_x + STAGE_W_DIP + 36.0,
                        panel_y + 30.0 + text_slide * 0.5,
                    ),
                    &br.subtitle,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                br.subtitle.SetOpacity(1.0);
            }

            // Progress bar & percentage (smoothly fades in/out via bar_t)
            let eff_bar_alpha = bar_t
                * enter_t
                * if is_done {
                    (1.0 - done_t).max(0.0)
                } else {
                    1.0
                };
            if eff_bar_alpha > 0.01 && !is_error && !is_ready {
                let bar_l = stage_x + (STAGE_W_DIP - BAR_W_DIP) / 2.0;
                let bar_t = panel_y + 44.0;
                let bar_r = bar_l + BAR_W_DIP;
                let bar_b = bar_t + BAR_H_DIP;
                br.track.SetOpacity(eff_bar_alpha);
                target.FillRoundedRectangle(&rrect(bar_l, bar_t, bar_r, bar_b, 4.0), &br.track);
                br.track.SetOpacity(1.0);

                if indeterminate {
                    let raw_t = if motion {
                        (elapsed / 1.32).fract()
                    } else {
                        0.5
                    };
                    let eased_t = 0.5 - 0.5 * (raw_t * PI).cos();
                    let span = if motion {
                        0.24 + 0.22 * (raw_t * PI).sin()
                    } else {
                        0.34
                    };
                    let seg_w = BAR_W_DIP * span;
                    let x0 = if motion {
                        bar_l + (BAR_W_DIP + seg_w) * eased_t - seg_w
                    } else {
                        bar_l + (BAR_W_DIP - seg_w) / 2.0
                    };
                    let cl = x0.max(bar_l);
                    let cr = (x0 + seg_w).min(bar_r);
                    if cr > cl {
                        let edge = D2D1_COLOR_F {
                            a: 0.62 * eff_bar_alpha,
                            ..pal.accent
                        };
                        let main = D2D1_COLOR_F {
                            a: eff_bar_alpha,
                            ..pal.accent
                        };
                        let mid = D2D1_COLOR_F {
                            a: eff_bar_alpha,
                            ..pal.accent_bright
                        };
                        let stops = [
                            D2D1_GRADIENT_STOP {
                                position: 0.0,
                                color: edge,
                            },
                            D2D1_GRADIENT_STOP {
                                position: 0.35,
                                color: main,
                            },
                            D2D1_GRADIENT_STOP {
                                position: 0.55,
                                color: mid,
                            },
                            D2D1_GRADIENT_STOP {
                                position: 0.78,
                                color: main,
                            },
                            D2D1_GRADIENT_STOP {
                                position: 1.0,
                                color: edge,
                            },
                        ];
                        if let Ok(coll) = target.CreateGradientStopCollection(
                            &stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        ) && let Ok(grad) = target.CreateLinearGradientBrush(
                            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                startPoint: pt(x0, bar_t),
                                endPoint: pt(x0 + seg_w, bar_t),
                            },
                            None,
                            &coll,
                        ) {
                            target.FillRoundedRectangle(&rrect(cl, bar_t, cr, bar_b, 4.0), &grad);
                        } else {
                            br.accent.SetOpacity(eff_bar_alpha);
                            target.FillRoundedRectangle(
                                &rrect(cl, bar_t, cr, bar_b, 4.0),
                                &br.accent,
                            );
                            br.accent.SetOpacity(1.0);
                        }
                    }
                } else if display_progress > 0.0 {
                    let fill_w = (BAR_W_DIP * display_progress).clamp(BAR_H_DIP, BAR_W_DIP);
                    let fill_r = bar_l + fill_w;
                    br.accent.SetOpacity(eff_bar_alpha);
                    target
                        .FillRoundedRectangle(&rrect(bar_l, bar_t, fill_r, bar_b, 4.0), &br.accent);
                    br.accent.SetOpacity(1.0);
                    if motion && !is_done {
                        let sw = (fill_w * 0.42).max(36.0);
                        let sx = bar_l + (fill_w + sw) * (elapsed / 1.5).fract() - sw;
                        let cl = sx.max(bar_l);
                        let cr = (sx + sw).min(fill_r);
                        if cr > cl {
                            let stops = [
                                D2D1_GRADIENT_STOP {
                                    position: 0.0,
                                    color: color(0xffffff, 0.0),
                                },
                                D2D1_GRADIENT_STOP {
                                    position: 0.5,
                                    color: color(0xffffff, 0.25 * eff_bar_alpha),
                                },
                                D2D1_GRADIENT_STOP {
                                    position: 1.0,
                                    color: color(0xffffff, 0.0),
                                },
                            ];
                            if let Ok(coll) = target.CreateGradientStopCollection(
                                &stops,
                                D2D1_GAMMA_2_2,
                                D2D1_EXTEND_MODE_CLAMP,
                            ) && let Ok(grad) = target.CreateLinearGradientBrush(
                                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                    startPoint: pt(sx, bar_t),
                                    endPoint: pt(sx + sw, bar_t),
                                },
                                None,
                                &coll,
                            ) {
                                target
                                    .FillRoundedRectangle(&rrect(cl, bar_t, cr, bar_b, 4.0), &grad);
                            }
                        }
                    }
                }

                if !pct_text.is_empty() {
                    br.accent.SetOpacity(eff_bar_alpha);
                    let p = wide(&pct_text);
                    target.DrawText(
                        &p[..p.len() - 1],
                        &self.gfx.fmt_percent,
                        &rect(
                            stage_x,
                            panel_y + 60.0,
                            stage_x + STAGE_W_DIP,
                            panel_y + 84.0,
                        ),
                        &br.accent,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                    br.accent.SetOpacity(1.0);
                }
            }

            // Quiet low-integrity notice if running from a sandboxed folder
            if low_integrity && !is_error {
                let note = wide("当前目录权限较低，建议移动到「下载」目录后运行。");
                target.DrawText(
                    &note[..note.len() - 1],
                    &self.gfx.fmt_subtitle,
                    &rect(
                        24.0,
                        body_bottom - 28.0,
                        WINDOW_W_DIP - 24.0,
                        body_bottom - 6.0,
                    ),
                    &br.error,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            // Sliding 64px footer (Ready / Cancelled / Failed)
            if footer_t > 0.01 {
                let slide_y = (1.0 - footer_t) * 18.0;
                let footer_top = WINDOW_H_DIP - FOOTER_H_DIP + slide_y;
                br.divider.SetOpacity(footer_t);
                target.FillRectangle(
                    &rect(0.0, footer_top, WINDOW_W_DIP, footer_top + 1.0),
                    &br.divider,
                );
                br.divider.SetOpacity(1.0);

                // Source tabs with smoothly sliding pill indicator on uncached Ready screen
                let has_source_tabs = buttons.iter().any(|b| b.id == HitId::SourceSmart);
                if has_source_tabs {
                    draw_source_tabs(
                        target,
                        br,
                        &self.gfx.fmt_link_center,
                        &buttons,
                        source_pos,
                        &hover,
                        pal,
                        footer_t,
                        slide_y,
                    );
                }

                // Footer link (打开文件夹 / 在浏览器打开下载页) with animated underline
                if let Some(btn) = buttons.iter().find(|b| b.id == HitId::FooterLink) {
                    let h = hover[HitId::FooterLink.index()];
                    let p = press[HitId::FooterLink.index()];
                    let (link_text, max_uw) = match &phase_clone {
                        Phase::Failed { .. } => ("在浏览器打开下载页", 108.0),
                        _ => ("打开文件夹", 60.0),
                    };
                    let mut tr = btn.bounds;
                    tr.top += slide_y;
                    tr.bottom += slide_y;
                    let col = D2D1_COLOR_F {
                        a: footer_t * (0.9 + 0.1 * h - 0.1 * p),
                        ..pal.accent
                    };
                    let lt = wide(link_text);
                    target.DrawText(
                        &lt[..lt.len() - 1],
                        &self.gfx.fmt_link,
                        &tr,
                        br.set_dynamic(col),
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                    if h > 0.01 {
                        let uw = max_uw * ease_out_cubic(h);
                        let ucol = D2D1_COLOR_F {
                            a: footer_t * 0.72 * h,
                            ..pal.accent
                        };
                        target.FillRectangle(
                            &rect(tr.left, tr.bottom - 5.0, tr.left + uw, tr.bottom - 4.0),
                            br.set_dynamic(ucol),
                        );
                    }
                }

                // Right footer buttons with elastic scale + hover/press blend + specular top hairline
                for btn in &buttons {
                    match btn.id {
                        HitId::Secondary => {
                            let label = match &phase_clone {
                                Phase::Ready { .. } => "取消",
                                Phase::Cancelled { .. } => "关闭",
                                _ => "换源重试",
                            };
                            let h = hover[HitId::Secondary.index()];
                            let p = press[HitId::Secondary.index()];
                            let mut b = btn.bounds;
                            b.top += slide_y;
                            b.bottom += slide_y;
                            let cx = (b.left + b.right) / 2.0;
                            let cy = (b.top + b.bottom) / 2.0;
                            let sc = 1.0 - 0.028 * p;
                            let bg = D2D1_COLOR_F {
                                a: footer_t,
                                ..lerp_color(lerp_color(pal.subtle, pal.hover, h), pal.pressed, p)
                            };
                            let brd = D2D1_COLOR_F {
                                a: footer_t,
                                ..lerp_color(pal.hairline, pal.hairline_hover, h * (1.0 - p * 0.4))
                            };
                            target.SetTransform(&scale_around(cx, cy, sc));
                            target.FillRoundedRectangle(
                                &rrect(b.left, b.top, b.right, b.bottom, 7.0),
                                br.set_dynamic(bg),
                            );
                            target.DrawRoundedRectangle(
                                &rrect(
                                    b.left + 0.5,
                                    b.top + 0.5,
                                    b.right - 0.5,
                                    b.bottom - 0.5,
                                    7.0,
                                ),
                                br.set_dynamic(brd),
                                1.0,
                                None,
                            );
                            br.text.SetOpacity(footer_t);
                            let mut tr = b;
                            tr.top += p * 0.8;
                            tr.bottom += p * 0.8;
                            let s = wide(label);
                            target.DrawText(
                                &s[..s.len() - 1],
                                &self.gfx.fmt_btn,
                                &tr,
                                &br.text,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                            br.text.SetOpacity(1.0);
                            target.SetTransform(&Matrix3x2::identity());
                        }
                        HitId::Primary => {
                            let label = match &phase_clone {
                                Phase::Ready { cached: true, .. } => "启动安装",
                                Phase::Ready {
                                    cached: false,
                                    has_partial: true,
                                }
                                | Phase::Cancelled { has_partial: true }
                                | Phase::Failed {
                                    has_partial: true, ..
                                } => "继续下载",
                                Phase::Ready {
                                    cached: false,
                                    has_partial: false,
                                } => "确认下载",
                                Phase::Cancelled { has_partial: false } => "重新下载",
                                _ => "重试",
                            };
                            let h = hover[HitId::Primary.index()];
                            let p = press[HitId::Primary.index()];
                            let mut b = btn.bounds;
                            b.top += slide_y;
                            b.bottom += slide_y;
                            let cx = (b.left + b.right) / 2.0;
                            let cy = (b.top + b.bottom) / 2.0;
                            let sc = 1.0 - 0.032 * p;
                            let bg = D2D1_COLOR_F {
                                a: footer_t,
                                ..lerp_color(
                                    lerp_color(pal.accent, pal.accent_hover, h),
                                    pal.accent_pressed,
                                    p,
                                )
                            };
                            target.SetTransform(&scale_around(cx, cy, sc));
                            target.FillRoundedRectangle(
                                &rrect(b.left, b.top, b.right, b.bottom, 7.0),
                                br.set_dynamic(bg),
                            );
                            let spec_alpha = (0.24 + 0.10 * h - 0.18 * p).max(0.05) * footer_t;
                            br.white.SetOpacity(spec_alpha);
                            target.FillRectangle(
                                &rect(b.left + 6.0, b.top + 1.0, b.right - 6.0, b.top + 2.0),
                                &br.white,
                            );
                            br.white.SetOpacity(1.0);
                            br.accent_fg.SetOpacity(footer_t);
                            let mut tr = b;
                            tr.top += p * 0.8;
                            tr.bottom += p * 0.8;
                            let s = wide(label);
                            target.DrawText(
                                &s[..s.len() - 1],
                                &self.gfx.fmt_btn,
                                &tr,
                                &br.accent_fg,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                            br.accent_fg.SetOpacity(1.0);
                            target.SetTransform(&Matrix3x2::identity());
                        }
                        _ => {}
                    }
                }
            }

            // Quiet borderless strip while checking / downloading (fades in/out smoothly)
            if strip_t > 0.01 && footer_t < 0.99 {
                let eff = strip_t * (1.0 - footer_t);
                let slide_y = (1.0 - eff) * 8.0;
                draw_source_tabs(
                    target,
                    br,
                    &self.gfx.fmt_link_center,
                    &buttons,
                    source_pos,
                    &hover,
                    pal,
                    eff,
                    slide_y,
                );
                if let Some(btn) = buttons.iter().find(|b| b.id == HitId::CancelLink) {
                    let h = hover[HitId::CancelLink.index()];
                    let p = press[HitId::CancelLink.index()];
                    let mut tr = btn.bounds;
                    tr.top += slide_y + p * 0.6;
                    tr.bottom += slide_y + p * 0.6;
                    let col = D2D1_COLOR_F {
                        a: eff * (0.68 + 0.28 * h),
                        ..lerp_color(pal.muted, pal.text, h)
                    };
                    let s = wide("取消");
                    target.DrawText(
                        &s[..s.len() - 1],
                        &self.gfx.fmt_link_center,
                        &tr,
                        br.set_dynamic(col),
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }

            if win10_border {
                target.DrawRoundedRectangle(
                    &rrect(0.5, 0.5, WINDOW_W_DIP - 0.5, WINDOW_H_DIP - 0.5, 8.0),
                    &br.window_border,
                    1.0,
                    None,
                );
            }

            target.EndDraw(None, None).is_ok()
        }
    }
}
