use super::*;
impl AppState {
    pub(super) fn layout_buttons(&mut self) {
        self.buttons.clear();
        let w = WINDOW_W_DIP;
        let h = WINDOW_H_DIP;

        if !matches!(
            self.phase,
            Phase::Verifying | Phase::Launching { .. } | Phase::Launched
        ) {
            self.buttons.push(ButtonRect {
                id: HitId::Close,
                bounds: rect(w - 5.0 - CLOSE_W_DIP, 4.0, w - 5.0, 4.0 + CLOSE_H_DIP),
            });
        }

        if self.shows_footer() {
            let footer_top = h - FOOTER_H_DIP;
            let btn_h = 36.0;
            let btn_y = footer_top + (FOOTER_H_DIP - btn_h) / 2.0;
            let right_edge = w - 24.0;
            match &self.phase {
                Phase::Ready { cached, .. } => {
                    if *cached {
                        self.buttons.push(ButtonRect {
                            id: HitId::FooterLink,
                            bounds: rect(24.0, btn_y + 4.0, 108.0, btn_y + btn_h - 4.0),
                        });
                    } else {
                        for (i, id) in [HitId::SourceSmart, HitId::SourceCnb, HitId::SourceGithub]
                            .into_iter()
                            .enumerate()
                        {
                            self.buttons.push(ButtonRect {
                                id,
                                bounds: source_pill_bounds(i, btn_y + 5.0, btn_y + btn_h - 5.0),
                            });
                        }
                    }
                    let primary_w = 104.0;
                    self.buttons.push(ButtonRect {
                        id: HitId::Primary,
                        bounds: rect(right_edge - primary_w, btn_y, right_edge, btn_y + btn_h),
                    });
                    let sec_right = right_edge - primary_w - 9.0;
                    self.buttons.push(ButtonRect {
                        id: HitId::Secondary,
                        bounds: rect(sec_right - 76.0, btn_y, sec_right, btn_y + btn_h),
                    });
                }
                Phase::Cancelled { .. } => {
                    let primary_w = 104.0;
                    self.buttons.push(ButtonRect {
                        id: HitId::Primary,
                        bounds: rect(right_edge - primary_w, btn_y, right_edge, btn_y + btn_h),
                    });
                    let sec_right = right_edge - primary_w - 9.0;
                    self.buttons.push(ButtonRect {
                        id: HitId::Secondary,
                        bounds: rect(sec_right - 76.0, btn_y, sec_right, btn_y + btn_h),
                    });
                }
                Phase::Failed { has_partial, .. } => {
                    let primary_w = if *has_partial { 104.0 } else { 96.0 };
                    self.buttons.push(ButtonRect {
                        id: HitId::Primary,
                        bounds: rect(right_edge - primary_w, btn_y, right_edge, btn_y + btn_h),
                    });
                    let sec_right = right_edge - primary_w - 9.0;
                    self.buttons.push(ButtonRect {
                        id: HitId::Secondary,
                        bounds: rect(sec_right - 92.0, btn_y, sec_right, btn_y + btn_h),
                    });
                    self.buttons.push(ButtonRect {
                        id: HitId::FooterLink,
                        bounds: rect(24.0, btn_y + 4.0, 146.0, btn_y + btn_h - 4.0),
                    });
                }
                _ => {}
            }
        } else if self.shows_strip() {
            let strip_y = h - QUIET_STRIP_H_DIP;
            for (i, id) in [HitId::SourceSmart, HitId::SourceCnb, HitId::SourceGithub]
                .into_iter()
                .enumerate()
            {
                self.buttons.push(ButtonRect {
                    id,
                    bounds: source_pill_bounds(i, strip_y + 5.0, strip_y + 31.0),
                });
            }
            self.buttons.push(ButtonRect {
                id: HitId::CancelLink,
                bounds: rect(w - 64.0, strip_y + 5.0, w - 22.0, strip_y + 31.0),
            });
        }
    }

    pub(super) fn hit_test(&self, x: f32, y: f32) -> Option<HitId> {
        self.buttons
            .iter()
            .rev()
            .find(|btn| hit_contains(btn.bounds, x, y))
            .map(|btn| btn.id)
    }
}
