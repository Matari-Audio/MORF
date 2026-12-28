#![forbid(unsafe_code)]
//! `morf-kit-presets`: headless preset browser controller, query/sort/filter model,
//! and thin composable MORF 2 slot primitives (`header_bar`, `search_bar`,
//! `category_pills`, `preset_row`, `inline_name_form`, `footer_bar`, `empty_state`,
//! `preset_detail_pane`).

pub mod bar;
pub mod controller;
pub mod model;
pub mod slots;

pub use bar::{
    PresetBarAction, PresetBarItem, PresetBarSpec, PresetBarState, PresetNaming, preset_bar,
};
pub use controller::{BrowserForm, EscapeEffect, PresetBrowserController};
pub use model::{
    PresetDetailModel, PresetEntry, PresetFilter, PresetItem, PresetShelf, PresetSort,
    PresetSortOrder, PreviewState, RenameDraft, RenameError, RowMenuAction, collect_creators,
    collect_folders, collect_tags, filter_presets, matches_query, query_presets, step_index,
};
pub use slots::{
    CategoryPill, DetailAction, FooterBarEvents, HeaderBarEvents, HeaderBarSpec, InlineFormEvents,
    InlineNameFormSpec, PresetPicker, PresetRowEvents, PresetRowSpec, SearchBarEvents,
    category_pills, empty_state, footer_bar, header_bar, inline_name_form, preset_detail_pane,
    preset_row, search_bar,
};

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Input, Ui, col};
    use morf_kit::Tokens;
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn picker_keeps_search_and_actions_outside_scrolling_results() {
        let t = Tokens::studio();
        for (w, h) in [(320.0, 220.0), (760.0, 540.0)] {
            let mut bench = Bench::new((w, h));
            let mut query = String::new();
            let mut keep = false;
            let mut view = |ui: &mut Ui| {
                let (search, _) = search_bar(ui, &t, "search", &mut query, "Search");
                let (footer, event) = footer_bar(ui, &t, "save", "cancel", "keep");
                keep |= event.keep;
                let rows = (0..80).map(|i| morf_kit::label(&t, format!("Preset {i}")).el());
                let filters = morf_kit::label(&t, "Factory · User · Favorites")
                    .el()
                    .id("shelves");
                let picker = PresetPicker::new("results", search, rows)
                    .filters(filters)
                    .footer(footer)
                    .show(ui, &t);
                col([picker]).center().full()
            };
            bench.frame(Input::default(), &mut view);
            let (search, list, action) = (
                bench.rect("search"),
                bench.rect("results"),
                bench.rect("keep"),
            );
            let filters = bench.rect("shelves");
            assert!(search.y >= 0.0 && search.y + search.h <= filters.y);
            assert!(filters.h > 0.0 && filters.y + filters.h <= list.y && list.h > 0.0);
            assert!(
                list.y + list.h <= action.y && action.y + action.h <= h && action.x + action.w <= w,
                "{list:?} {action:?}"
            );
            bench.click(centre(action), &mut view);
            assert!(keep);
        }
    }

    fn sample_presets() -> Vec<PresetEntry> {
        vec![
            PresetEntry::new("f1", "Warm Pad", "Pads")
                .with_author("Studio")
                .with_tags(["analog", "warm"])
                .with_modified_unix_secs(100),
            PresetEntry::new("f2", "Sub Bass", "Bass")
                .with_author("Factory")
                .with_tags(["deep", "mono"])
                .with_favorite(true)
                .with_modified_unix_secs(200),
            PresetEntry::new("u1", "Custom Lead", "Leads")
                .with_user(true)
                .with_author("User")
                .with_tags(["bright", "warm"])
                .with_path("/tmp/custom_lead.preset")
                .with_modified_unix_secs(300),
        ]
    }

    #[test]
    fn query_and_collect_handle_facets_and_sorting() {
        let items = sample_presets();
        assert_eq!(
            collect_folders(&items, PresetShelf::All),
            vec!["Bass", "Leads", "Pads"]
        );
        assert_eq!(
            collect_creators(&items, PresetShelf::All),
            vec!["Factory", "Studio", "User"]
        );
        assert_eq!(
            collect_tags(&items, PresetShelf::All),
            vec!["analog", "bright", "deep", "mono", "warm"]
        );

        let mut filter = PresetFilter::default();
        filter.toggle_tag("warm");
        let by_date = query_presets(&items, &filter, PresetSortOrder::new(PresetSort::Date));
        assert_eq!(
            by_date.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["u1", "f1"]
        );

        let rev = query_presets(
            &items,
            &filter,
            PresetSortOrder::new(PresetSort::Date).with_reversed(true),
        );
        assert_eq!(
            rev.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["f1", "u1"]
        );
    }

    #[test]
    fn controller_lifecycle_escape_hierarchy_and_deleted_id_safety() {
        let mut ctrl: PresetBrowserController<String, Vec<u8>> = PresetBrowserController::new();
        ctrl.on_loaded("u1".into());
        assert_eq!(ctrl.active.as_deref(), Some("u1"));
        assert!(!ctrl.dirty);

        ctrl.open_with(vec![1, 2, 3]);
        assert!(ctrl.open);
        assert!(ctrl.has_restore());

        // Enter Save form -> Escape closes form first.
        ctrl.begin_save("New Preset");
        assert!(!ctrl.arm_or_confirm_overwrite("New Preset"));
        assert!(ctrl.is_overwrite_armed());
        assert!(ctrl.arm_or_confirm_overwrite("new preset"));
        assert_eq!(ctrl.handle_escape(true), EscapeEffect::ClosedForm);
        assert!(!ctrl.has_form());

        // Arm delete -> Escape clears delete next.
        assert!(!ctrl.arm_or_confirm_delete("u1".into()));
        assert_eq!(ctrl.handle_escape(true), EscapeEffect::ClearedDelete);
        assert!(ctrl.delete_armed.is_none());

        // Search query -> Escape clears query next.
        ctrl.query = "bass".into();
        assert_eq!(ctrl.handle_escape(true), EscapeEffect::ClearedQuery);
        assert!(ctrl.query.is_empty());

        // Final Escape signals close; deleting u1 beforehand prevents restoring u1.
        ctrl.on_deleted(&"u1".into());
        assert!(ctrl.active.is_none());
        assert!(ctrl.dirty);
        assert_eq!(ctrl.handle_escape(true), EscapeEffect::CloseBrowser);
        let restored = ctrl.close_cancel(|id| id != "u1");
        assert_eq!(restored, Some(vec![1, 2, 3]));
        assert!(ctrl.active.is_none());
        assert!(ctrl.dirty);
    }

    #[test]
    fn step_index_wraps_both_ways() {
        assert_eq!(step_index(0, None, true), None);
        assert_eq!(step_index(3, None, true), Some(0));
        assert_eq!(step_index(3, None, false), Some(2));
        assert_eq!(step_index(3, Some(2), true), Some(0));
        assert_eq!(step_index(3, Some(0), false), Some(2));
        assert_eq!(step_index(3, Some(7), true), Some(0));
    }

    #[test]
    fn header_bar_and_preset_row_emit_slot_events() {
        let tokens = Tokens::default();
        let mut bench = Bench::new((640.0, 120.0));
        let mut last_hdr = HeaderBarEvents::default();
        let mut last_row = PresetRowEvents::default();

        let step = |ui: &mut Ui, hdr: &mut HeaderBarEvents, row_ev: &mut PresetRowEvents| {
            let mut spec = HeaderBarSpec::new("h.prev", "h.trig", "h.next", "Sub Bass");
            spec.save_id = Some("h.save");
            spec.favorite_id = Some("h.fav");
            spec.ab_id = Some("h.ab");
            let (h_el, he) = header_bar(ui, &tokens, spec);
            *hdr = he;
            let (r_el, re) = preset_row(
                ui,
                &tokens,
                PresetRowSpec {
                    row_id: "r.0",
                    fav_id: Some("r.0.fav"),
                    rename_id: Some("r.0.ren"),
                    delete_id: Some("r.0.del"),
                    name: "Custom Lead",
                    meta_badge: "Leads",
                    active: true,
                    highlighted: false,
                    favorite: false,
                    delete_armed: false,
                    row_height: None,
                    star_width: None,
                    star_content: None,
                },
            );
            *row_ev = re;
            morf::prelude::col![h_el, r_el]
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut last_hdr, &mut last_row)
        });

        let pos = centre(bench.rect("h.save"));
        bench.click(pos, &mut |ui| step(ui, &mut last_hdr, &mut last_row));
        assert!(last_hdr.save);

        let pos = centre(bench.rect("r.0.fav"));
        bench.click(pos, &mut |ui| step(ui, &mut last_hdr, &mut last_row));
        assert!(last_row.toggle_favorite);
        assert!(!last_row.clicked);
    }

    #[test]
    fn category_pills_and_inline_form_work_end_to_end() {
        let tokens = Tokens::default();
        let mut bench = Bench::new((480.0, 140.0));
        let pills = [
            CategoryPill::new("All").with_count(3),
            CategoryPill::new("Bass").with_count(1),
        ];
        let mut picked = None;
        let mut name = "My Patch".to_owned();
        let mut form_ev = InlineFormEvents::default();

        let step = |ui: &mut Ui,
                    picked: &mut Option<usize>,
                    name: &mut String,
                    fe: &mut InlineFormEvents| {
            let (p_el, p) = category_pills(ui, &tokens, "cat", &pills, Some(0));
            *picked = p;
            let (f_el, ev) = inline_name_form(
                ui,
                &tokens,
                InlineNameFormSpec {
                    input_id: "f.in",
                    submit_id: "f.ok",
                    cancel_id: "f.cancel",
                    title: "Save",
                    submit_label: "Save",
                    placeholder: "Name…",
                },
                name,
            );
            *fe = ev;
            morf::prelude::col![p_el, f_el]
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut picked, &mut name, &mut form_ev)
        });

        let pos = centre(bench.rect("cat/1"));
        bench.click(pos, &mut |ui| {
            step(ui, &mut picked, &mut name, &mut form_ev)
        });
        assert_eq!(picked, Some(1));

        let pos = centre(bench.rect("f.ok"));
        bench.click(pos, &mut |ui| {
            step(ui, &mut picked, &mut name, &mut form_ev)
        });
        assert!(form_ev.submitted);
    }

    #[test]
    fn close_cancel_preserves_clean_none_and_marks_deleted_active_dirty() {
        let mut ctrl: PresetBrowserController<String, u32> = PresetBrowserController::new();
        assert!(ctrl.active.is_none());
        assert!(!ctrl.dirty);

        ctrl.open_with(42);
        ctrl.on_loaded("f1".into());
        assert_eq!(ctrl.close_cancel(|_| true), Some(42));
        assert!(ctrl.active.is_none());
        assert!(
            !ctrl.dirty,
            "clean None active must stay clean after close_cancel"
        );

        ctrl.on_loaded("u1".into());
        ctrl.open_with(99);
        assert_eq!(ctrl.close_cancel(|id| id != "u1"), Some(99));
        assert!(ctrl.active.is_none());
        assert!(
            ctrl.dirty,
            "deleted active preset must become dirty after close_cancel"
        );
    }

    #[test]
    fn rename_draft_validation_and_errors() {
        let item = PresetEntry::new("u1", "Lead", "Leads").with_user(true);
        let mut draft = RenameDraft::from_item(&item);
        assert_eq!(
            draft.validate(),
            Ok(("Lead".to_owned(), "Leads".to_owned()))
        );

        draft.name = "   ".into();
        assert_eq!(draft.validate(), Err(RenameError::EmptyName));
        assert_eq!(
            RenameError::EmptyName.to_string(),
            "preset name cannot be empty"
        );

        draft.name = "Renamed".into();
        draft.category = "  ".into();
        assert_eq!(
            draft.validate_typed(false),
            Ok(("Renamed".to_owned(), String::new()))
        );
        assert_eq!(draft.validate_typed(true), Err(RenameError::EmptyCategory));
        assert_eq!(
            RenameError::EmptyCategory.to_string(),
            "preset category cannot be empty"
        );
    }

    #[test]
    fn detail_pane_preview_state_and_row_menu_actions() {
        let item = PresetEntry::new("u1", "Custom Lead", "Leads")
            .with_user(true)
            .with_author("User")
            .with_description("Bright mono lead")
            .with_notes("Mod wheel opens filter")
            .with_tags(["bright", "warm"])
            .with_path("/tmp/custom_lead.preset");

        let idle = PreviewState::Idle;
        assert_eq!(idle.active_id(), None);
        assert_eq!(idle.progress(), None);

        let playing = PreviewState::playing("u1", f32::NAN);
        assert!(playing.is_playing_id("u1"));
        assert_eq!(playing.progress(), Some(0.0));

        let loading = PreviewState::Loading { id: "u1".into() };
        assert!(loading.is_loading_id("u1"));
        assert_eq!(loading.active_id(), Some("u1"));

        let actions = RowMenuAction::available_for(&item, true, true);
        assert_eq!(
            actions,
            vec![
                RowMenuAction::Load,
                RowMenuAction::ToggleFavorite,
                RowMenuAction::Rename,
                RowMenuAction::Delete,
                RowMenuAction::RevealInFileManager,
                RowMenuAction::CopyPath,
            ]
        );
        assert!(RowMenuAction::Delete.is_danger());
        assert_eq!(RowMenuAction::ToggleFavorite.label(true), "Unfavorite");

        let tokens = Tokens::default();
        let model = PresetDetailModel::from_item(&item, PreviewState::playing("u1", 0.5));
        let mut active_tags = Vec::new();
        let mut last_action = None;
        let mut bench = Bench::new((420.0, 260.0));

        let step = |ui: &mut Ui, tags: &mut Vec<String>, act: &mut Option<DetailAction>| {
            let (el, a) = preset_detail_pane(ui, &tokens, "det", &model, tags, true);
            *act = a;
            el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut active_tags, &mut last_action)
        });

        let tag_pos = centre(bench.rect("det.tag.0"));
        bench.click(tag_pos, &mut |ui| {
            step(ui, &mut active_tags, &mut last_action)
        });
        assert_eq!(last_action, Some(DetailAction::ToggleTag("bright".into())));
        assert_eq!(active_tags, vec!["bright"]);

        let pv_pos = centre(bench.rect("det.preview"));
        bench.click(pv_pos, &mut |ui| {
            step(ui, &mut active_tags, &mut last_action)
        });
        assert_eq!(last_action, Some(DetailAction::TogglePreview("u1".into())));

        let ren_pos = centre(bench.rect("det.rename"));
        bench.click(ren_pos, &mut |ui| {
            step(ui, &mut active_tags, &mut last_action)
        });
        assert_eq!(last_action, Some(DetailAction::Rename("u1".into())));

        let del_pos = centre(bench.rect("det.delete"));
        bench.click(del_pos, &mut |ui| {
            step(ui, &mut active_tags, &mut last_action)
        });
        assert_eq!(last_action, Some(DetailAction::Delete("u1".into())));

        let rev_pos = centre(bench.rect("det.reveal"));
        bench.click(rev_pos, &mut |ui| {
            step(ui, &mut active_tags, &mut last_action)
        });
        assert_eq!(last_action, Some(DetailAction::Reveal("u1".into())));
    }

    #[test]
    fn header_bar_emits_all_actions_and_hides_optional_ab() {
        let tokens = Tokens::default();
        let mut bench = Bench::new((640.0, 64.0));
        let mut last = HeaderBarEvents::default();

        let step_all = |ui: &mut Ui, out: &mut HeaderBarEvents| {
            let mut spec = HeaderBarSpec::new("h.prev", "h.trig", "h.next", "Sub Bass");
            spec.save_id = Some("h.save");
            spec.favorite_id = Some("h.fav");
            spec.init_id = Some("h.init");
            spec.ab_id = Some("h.ab");
            spec.dirty = true;
            let (el, ev) = header_bar(ui, &tokens, spec);
            *out = ev;
            el
        };

        bench.frame(Input::default(), &mut |ui| step_all(ui, &mut last));

        for (id, check) in [
            (
                "h.prev",
                (|e: HeaderBarEvents| e.prev) as fn(HeaderBarEvents) -> bool,
            ),
            ("h.trig", |e| e.toggle),
            ("h.next", |e| e.next),
            ("h.fav", |e| e.favorite),
            ("h.save", |e| e.save),
            ("h.init", |e| e.init),
            ("h.ab", |e| e.toggle_ab),
        ] {
            let pos = centre(bench.rect(id));
            bench.click(pos, &mut |ui| step_all(ui, &mut last));
            assert!(check(last), "expected click on {id}");
        }

        let mut bench_min = Bench::new((480.0, 64.0));
        bench_min.frame(Input::default(), &mut |ui| {
            let spec = HeaderBarSpec::new("m.prev", "m.trig", "m.next", "Clean");
            header_bar(ui, &tokens, spec).0
        });
        assert!(bench_min.ui.rect("m.trig").is_some());
        assert!(bench_min.ui.rect("m.ab").is_none());
    }

    #[test]
    fn controller_window_pagination_helpers() {
        let mut ctrl: PresetBrowserController<usize> = PresetBrowserController::new();
        ctrl.scroll_top = 10;
        ctrl.clamp_window(12, 7);
        assert_eq!(ctrl.scroll_top, 5);
        assert_eq!(ctrl.page_range(12, 7), 5..12);

        ctrl.step_window(-2, 12, 7);
        assert_eq!(ctrl.scroll_top, 3);
        assert_eq!(ctrl.page_range(12, 7), 3..10);

        ctrl.step_window(-10, 12, 7);
        assert_eq!(ctrl.scroll_top, 0);

        ctrl.step_window(10, 12, 7);
        assert_eq!(ctrl.scroll_top, 5);
    }

    #[test]
    fn search_bar_footer_bar_and_empty_state_render_and_emit() {
        let tokens = Tokens::default();
        let mut bench = Bench::new((480.0, 160.0));
        let mut query = "bass".to_owned();
        let mut search_ev = SearchBarEvents::default();
        let mut foot_ev = FooterBarEvents::default();

        let step =
            |ui: &mut Ui, q: &mut String, se: &mut SearchBarEvents, fe: &mut FooterBarEvents| {
                let (s_el, s) = search_bar(ui, &tokens, "sb", q, "Search…");
                let e_el = empty_state(&tokens, "No matching presets");
                let (f_el, f) = footer_bar(ui, &tokens, "ft.save", "ft.cancel", "ft.keep");
                *se = s;
                *fe = f;
                morf::prelude::col![s_el, e_el, f_el]
            };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut query, &mut search_ev, &mut foot_ev)
        });

        let clear_pos = centre(bench.rect("sb::action"));
        bench.click(clear_pos, &mut |ui| {
            step(ui, &mut query, &mut search_ev, &mut foot_ev)
        });
        assert!(query.is_empty());
        assert!(search_ev.cleared);

        for (id, check) in [
            (
                "ft.save",
                (|e: FooterBarEvents| e.save) as fn(FooterBarEvents) -> bool,
            ),
            ("ft.cancel", |e| e.cancel),
            ("ft.keep", |e| e.keep),
        ] {
            let pos = centre(bench.rect(id));
            bench.click(pos, &mut |ui| {
                step(ui, &mut query, &mut search_ev, &mut foot_ev)
            });
            assert!(check(foot_ev), "expected click on {id}");
        }
    }
}
