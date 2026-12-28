//! **Tests of the app on the headless kit** ([`crate::testkit::headless`]): what the app decides, run in this process on the core the window runs on, a file per
//! feature. Each names the app-launching test it stands in for, where it replaced one.

mod back_after_a_jump;
mod changed_under_edits;
mod click_cost;
mod closing;
mod compare;
mod compare_wake;
mod contents;
mod controls;
mod copy_link;
mod coverage;
mod editing;
mod encrypted_sleep;
mod exits;
mod exports;
pub(crate) mod files;
mod find;
mod find_announces;
mod find_text_sealed;
mod finding;
mod first_show;
mod getting;
mod highlight;
mod hit_links;
mod idle_wakeups;
mod image_select;
mod inner_guards;
mod input_to_frame;
mod late_lock;
mod late_lock_order;
mod launch;
mod levels;
pub(super) mod life_locks;
mod life_script;
mod link_open;
mod locating;
mod menu_agents;
mod menu_twins;
mod navigation;
mod newer_read;
mod page_ids;
mod page_link;
mod palette;
mod palette_link;
mod password_not_kept;
mod passwords;
mod ref_commands;
// The count it reads is a debug build's only.
mod flick_cost;
#[cfg(debug_assertions)]
mod per_tab_work;
mod persons_lane;
mod print_descriptors;
mod print_protected;
pub(crate) mod printing;
mod protected_save;
mod quiet_files;
mod quit;
mod reading_later;
mod recent;
mod record_threads;
mod removal_pending;
mod selection;
mod sheets;
mod sidebar;
mod sleep_counts;
mod sleeping;
mod snapshot_tool;
mod system_takes;
mod tabs;
mod twins;
mod update;
mod update_guards;
mod update_menu;
mod update_saved;
mod view;
mod wake_costs;
mod window_reaches;
mod window_script;
mod withheld_compare;
pub(in crate::core) mod withheld_events;
mod withheld_routes;
mod withheld_shift;

// The scaffold's template (`tools/new-feature.sh`), compiled with the tests so a change that would break what it makes fails here.
#[path = "../../../../../tools/new-feature/headless.rs"]
mod scaffold_template;
