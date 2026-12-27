# Requirements

Source of all: the owner, 2026-12-26. Priority: M = must, S = should. "Test" names the kind of check; the test names are added when the parts are merged.

| ID | Requirement | Prio | Acceptance | Test |
|---|---|---|---|---|
| REQ-001 | One speed check in each clock hour, at a random minute | M | Simulated weeks show exactly one per hour, at least 15 minutes apart, also after a restart or suspend | unit |
| REQ-002 | Checks are hard to recognise as periodic tests | M | Minute, server, size, connections, order and pauses vary between checks | unit |
| REQ-003 | Measure download, upload, ping, jitter and packet loss | M | Known local servers give the expected values; one real check gives all values | unit, integration, manual |
| REQ-004 | Record provider, connection type and computer | M | Fields filled on a real wifi connection; public IP and city appear nowhere | unit, manual |
| REQ-005 | Record whether the computer was busy | M | Each limit marks the check and names the reason | unit |
| REQ-006 | Keep all data with timestamps in one SQLite file | M | Every field is equal after reading it back | integration |
| REQ-007 | At 100 MB delete the oldest 10 % | M | With a small limit: only the oldest go, nothing is deleted below the limit | integration |
| REQ-008 | At most 10 MiB down and 20 MiB up per check, adjustable | M | Bytes counted by a local server never exceed the limit | integration |
| REQ-009 | Record the test server of download and upload, and show whether it matters | M | Demo data with one slower server gives "yes" for download and "no" for upload | unit: `a_clearly_slower_server_matters`, `small_or_chance_differences_do_not_matter`, `servers_are_compared_on_the_same_connection_only`; end-to-end: `the_server_matters_for_download_and_not_for_upload`, `five_servers_have_a_row_each_and_no_mixed_up_colours` |
| REQ-010 | Find out where jitter starts and what goes together with it | M | Demo data with built-in causes is assigned to the right place | unit: `jitter_starts_at_the_nearest_point_that_explains_it`, `only_factors_that_go_together_with_jitter_are_listed`, `a_place_is_named_only_with_a_clear_majority`, `equal_values_stay_together_and_sides_never_contradict`, `the_same_pings_give_the_same_jitter_for_every_range`; end-to-end: `the_jitter_view_names_the_built_in_causes` |
| REQ-011 | One ping a minute between the checks; show outages | M | Simulated day: one per minute, none during a check; outages found, gaps are not outages | unit, integration |
| REQ-012 | Dashboard in the local browser with zoom, pan, time ranges and filters | M | The user journey works in a real browser with demo data | end-to-end: `presets_wheel_drag_keys_and_buttons_change_the_time`, `filters_change_the_count_and_reset_brings_all_back`, `a_check_opens_with_its_curves`, `the_csv_holds_the_shown_checks`, `the_page_survives_a_stop_of_the_server`, `an_empty_database_says_what_to_do` |
| REQ-013 | Say whether download and upload are slower than they should be | M | The sentence matches the known demo data; below 5 checks, or without comparable earlier ones, it says "not enough data"; random data gives false findings in at most 5 % of the runs | unit: `the_last_day_is_compared_with_the_time_before`, `moving_between_home_and_office_is_not_slow_or_fast`, `a_new_provider_has_no_usual_speed_yet`, `a_long_slowdown_does_not_hide_itself`, `evenings_are_compared_with_evenings`, `chance_is_not_shown_as_a_finding`, `a_line_whose_checks_scatter_is_not_called_slow`, `a_contract_counts_only_for_its_own_connections`; end-to-end: `slow_checks_are_measured_by_the_time_before`, `headline_and_tiles_match_the_numbers_of_the_api`, `a_contract_replaces_the_usual_speed_and_few_checks_give_no_verdict` |
| REQ-014 | Glass look, light and dark, readable | S | Screenshots; text contrast at least 4.5:1 | end-to-end: `light_and_dark_are_readable`, `a_phone_needs_no_sideways_scrolling`; manual: screenshots |
| REQ-015 | The dashboard is reachable only from this computer | M | Bound to 127.0.0.1; foreign Host headers are refused | integration |
| REQ-017 | The collector runs on demand in a terminal and ends cleanly with Ctrl-C | M | Ends within about 2 seconds; nothing is installed or left running | integration |
| REQ-018 | Crash-safe | M | After kill -9 during writing the database is intact and holds no half-stored check; a panic or a full disk does not end the collector | integration |
| REQ-019 | README with at least two real screenshots: collector in the terminal and dashboard | M | Both show the released version | manual |
| REQ-016 | All code in Rust | M | No Python or JavaScript source in the repository | pipeline |
