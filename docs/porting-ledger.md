# Porting ledger: Go tests to Rust

Generated from the frozen Go inventory in `docs/porting-ledger.json` by `scripts/parity.py ledger`.
The [coexistence tree](https://github.com/horus14-wq/microagentIRC/tree/48244c748ae5e9ea506c0551dc34ebc214e32479)
retains the Go files listed below. To update a mapping in `docs/porting-ledger-status.json`, run
`python3 scripts/parity.py ledger set 'pkg::TestName' --status ... --rust ... --check ...`.
A mapping identifies a counterpart. It does not establish that the test passed.
A partial mapping still needs coverage. Check-only cases use the listed script.
Opt-in cases require a separate run. See the [migration gates](rust-migration.md).

- test functions: **456** across 14 packages in 70 test files
- benchmarks: 6, fuzz targets: 1, harnesses: 1
- mapped: 402, check-only: 54, opt-in: 8, partial: 0, pending: 0

## Inventory

### `github.com/horus14-wq/microagentIRC/cmd/mairc`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestHumanAttention` | cmd/mairc/human_test.go:22 |  |  |  | mapped | cli::human::tests::attention_apply_and_frame |  |  |
| `TestHumanQuiet` | cmd/mairc/human_test.go:67 |  |  |  | mapped | cli::human::tests::quiet_hours_parse, cli::human::tests::quiet_windows_follow_wall_time_through_repeated_hours | scripts/test_app.py PrivateCLI.test_human_tail_room_and_quiet_window |  |
| `TestHumanTail` | cmd/mairc/human_test.go:97 |  |  |  | mapped | cli::human::tests::human_tail |  |  |
| `TestTokenModes` | cmd/mairc/main_test.go:149 |  |  |  | check-only |  | scripts/test_app.py App.test_token_modes_and_last_use |  |
| `TestTokenListLastUse` | cmd/mairc/main_test.go:204 |  |  |  | check-only |  | scripts/test_app.py App.test_token_modes_and_last_use |  |
| `TestUsageAndExitCodes` | cmd/mairc/main_test.go:240 |  | 1 |  | mapped | cli::tests::usage_and_exit_codes, install::acceptance::usage_errors_return_two | scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestInstallOnlyRejectsAnUnknownCLI` | cmd/mairc/main_test.go:273 |  |  |  | mapped | install::status::go_vectors::check_names_gives_install_usage_error |  |  |
| `TestDoctorOnlyRejectsAnUnknownCLI` | cmd/mairc/main_test.go:281 |  |  |  | mapped | install::status::go_vectors::check_names_gives_install_usage_error | scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestAskAcceptsOnlyYes` | cmd/mairc/main_test.go:289 |  |  |  | mapped | install::ask_accepts_only_yes |  |  |
| `TestInstallPrintWiresTheBinary` | cmd/mairc/main_test.go:305 |  |  |  | mapped | install::acceptance::print_matches_golden_and_writes_no_file | scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestConfigGetWorks` | cmd/mairc/main_test.go:314 |  |  |  | check-only |  | scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestHookIsSilentOnEveryProblem` | cmd/mairc/main_test.go:322 |  | 1 |  | mapped | hook::tests::every_problem_is_silent | scripts/test_app.py App.test_cli_usage_and_config, scripts/test_clients.py ClientTests.test_hook_silent_failures |  |
| `TestHookDeliversThroughTheDaemon` | cmd/mairc/main_test.go:345 |  |  |  | mapped | hook::tests::delivery_posts_one_exact_hook_request | scripts/test_app.py App.test_hook_output_and_missing_daemon, scripts/test_clients.py ClientTests.test_host_event_matrix |  |
| `TestHookUnderGrokConsumesOnlyWhatGrokDelivers` | cmd/mairc/main_test.go:359 |  |  |  | mapped | hook::tests::suppressed_host_events_do_not_consume_mail | scripts/test_app.py App.test_grok_only_consumes_visible_events, scripts/test_clients.py ClientTests.test_host_event_matrix |  |
| `TestConfigSetReloadsTheDaemon` | cmd/mairc/main_test.go:375 |  |  |  | check-only |  | scripts/test_app.py App.test_cli_usage_and_config, scripts/test_app.py PrivateCLI.test_status_reload_and_release |  |
| `TestConfigSetReportsADaemonThatIsDown` | cmd/mairc/main_test.go:384 |  |  |  | check-only |  | scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestRelease` | cmd/mairc/main_test.go:393 |  | 1 |  | check-only |  | scripts/test_app.py PrivateCLI.test_status_reload_and_release, scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestTail` | cmd/mairc/main_test.go:429 |  | 1 |  | mapped | cli::tail::tests::tail_line_formats | scripts/test_app.py PrivateCLI.test_tail_response_and_query_matrix, scripts/test_app.py App.test_tail_when_daemon_is_stopped |  |
| `TestTailInterrupted` | cmd/mairc/main_test.go:505 |  |  |  | mapped | cli::tail::live_tests::tail_interrupted |  |  |
| `TestStatus` | cmd/mairc/main_test.go:520 |  | 1 |  | check-only |  | scripts/test_app.py PrivateCLI.test_status_reload_and_release, scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestStdioForwardsOneRequestEndToEnd` | cmd/mairc/main_test.go:543 |  |  |  | mapped | shim::tests::forwards_initialize_then_tools_list | scripts/test_app.py App.test_round_trip_and_room_frequency, scripts/test_clients.py ClientTests.test_stdio_legacy_and_reinitialize |  |
| `TestBuildLinksOnlyAllowedModules` | cmd/mairc/main_test.go:562 |  |  |  | check-only |  | scripts/check-dependencies.py, cargo audit, cargo about generate | Reviewed direct Rust crates replace the Go SQLite-only policy. CI verifies bundled SQLite, locked checksums, licenses and native binary imports. |
| `TestUnstableDir` | cmd/mairc/main_test.go:627 |  |  |  | mapped | install::tests::prepare_binary_copies_unstable, install::tests::temporary_and_download_directories_match_whole_components |  |  |
| `TestCopyFile` | cmd/mairc/main_test.go:649 |  |  |  | mapped | install::tests::binary_copy_skips_identical_bytes_and_replaces_an_open_program_safely, install::tests::prepare_binary_copies_unstable |  |  |
| `TestUninstallSaysTheProgramStays` | cmd/mairc/main_test.go:716 |  |  |  | mapped | install::acceptance::binary_stays_says_the_program_stays |  |  |
| `TestNoticeHookOmitsProducerText` | cmd/mairc/notices_test.go:12 |  |  |  | check-only |  | scripts/test_clients.py ClientTests.test_notice_hook_omits_untrusted_producer_text |  |
| `TestNoticeProducerExitCodes` | cmd/mairc/notices_test.go:24 |  | 1 |  | mapped | coord::cli::tests::fail_exit_maps_status_to_go_codes |  |  |
| `TestNoticeCLI` | cmd/mairc/notices_test.go:41 |  |  |  | check-only |  | scripts/test_app.py PrivateCLI.test_notice_commands, scripts/test_app.py PrivateCLI.test_private_http_errors |  |
| `TestDetachRequestsJobBreakaway` | cmd/mairc/platform_windows_test.go:12 | windows |  |  | mapped | shim::tests::windows_detach_requests_job_breakaway_and_retries_without_it |  | Checks the Windows flags and fallback with an injected spawn operation. |
| `TestReadReviewKey` | cmd/mairc/review_key_test.go:10 |  |  |  | mapped | shim::tests::review_key_validation_and_file_rules |  |  |
| `TestReviewKeyUnixPermissions` | cmd/mairc/review_key_unix_test.go:13 | !windows |  |  | mapped | shim::tests::review_key_rejects_group_or_world_readable_file |  |  |
| `TestReviewCLIRequests` | cmd/mairc/reviews_test.go:16 |  |  |  | check-only |  | scripts/test_app.py PrivateCLI.test_review_requests |  |
| `TestReviewInvalidInputAndKey` | cmd/mairc/reviews_test.go:60 |  |  |  | check-only |  | scripts/test_app.py PrivateCLI.test_review_invalid_input_and_key |  |
| `TestReviewHTTPRefusalsAndRedirects` | cmd/mairc/reviews_test.go:85 |  | 1 |  | check-only |  | scripts/test_app.py PrivateCLI.test_private_http_errors |  |
| `TestReviewCompleteAndBoundedResponses` | cmd/mairc/reviews_test.go:104 |  | 1 |  | check-only |  | scripts/test_app.py PrivateCLI.test_review_response_bounds |  |
| `TestScreenFrame` | cmd/mairc/screen_test.go:16 |  |  |  | mapped | cli::screen::tests::frame_groups_lines, cli::screen::tests::screen_rows_keep_the_topic_roster_and_newest_lines_within_bounds |  |  |
| `TestShowScreen` | cmd/mairc/screen_test.go:89 |  |  |  | mapped | cli::screen::tests::show_screen_paints_and_stops |  |  |
| `TestScreenFetchWho` | cmd/mairc/screen_test.go:133 |  |  |  | mapped | cli::screen::tests::fetch_who_room_and_topic |  |  |
| `TestTailScreenNotATerminal` | cmd/mairc/screen_test.go:153 |  |  |  | mapped | cli::tail::live_tests::tail_screen_not_a_terminal |  |  |

### `github.com/horus14-wq/microagentIRC/e2e`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `harness:TestMain` | e2e/e2e_test.go:43 |  |  |  | check-only |  | scripts/test_app.py | The process suite accepts a selected binary and isolates each daemon. |
| `TestRoundTrip` | e2e/e2e_test.go:459 |  |  |  | check-only |  | scripts/test_app.py App.test_round_trip_and_room_frequency |  |
| `TestNothingNewCostsNothing` | e2e/e2e_test.go:503 |  |  |  | mapped | daemon::http::tests::seats::idle_hook_runs_no_sql_after_learning_a_session | scripts/test_app.py App.test_round_trip_and_room_frequency |  |
| `TestRoomLinesArriveEveryTenthEvent` | e2e/e2e_test.go:516 |  |  |  | check-only |  | scripts/test_app.py App.test_round_trip_and_room_frequency |  |
| `TestAnUrgentLineArrivesAtTheNextEvent` | e2e/e2e_test.go:538 |  |  |  | check-only |  | scripts/test_app.py App.test_round_trip_and_room_frequency |  |
| `TestLimitsAnswerVerbatim` | e2e/e2e_test.go:554 |  |  |  | check-only |  | scripts/test_app.py App.test_limits_and_private_cooldown |  |
| `TestANameIsRememberedForItsSeat` | e2e/e2e_test.go:592 |  |  |  | check-only |  | scripts/test_app.py App.test_retention_and_reconnect |  |
| `TestADaemonRestartIsSurvived` | e2e/e2e_test.go:606 |  |  |  | check-only |  | scripts/test_app.py App.test_retention_and_reconnect |  |
| `TestWithoutADaemonTheHookIsSilentAndFast` | e2e/e2e_test.go:620 |  |  |  | check-only |  | scripts/test_app.py App.test_hook_output_and_missing_daemon |  |
| `TestClaudeCodeHookOutput` | e2e/e2e_test.go:634 |  |  |  | check-only |  | scripts/test_app.py App.test_hook_output_and_missing_daemon |  |
| `TestOnlyTheNewestMessagesAreKept` | e2e/e2e_test.go:683 |  |  |  | check-only |  | scripts/test_app.py App.test_retention_and_reconnect |  |
| `TestStreamableHTTP` | e2e/e2e_test.go:699 |  |  |  | check-only |  | scripts/test_app.py App.test_http_authority_and_explicit_hook, scripts/test_app.py App.test_embedded_skill_and_paged_members |  |
| `TestARoomReachesOnlyItsMembers` | e2e/e2e_test.go:752 |  |  |  | check-only |  | scripts/test_app.py App.test_room_isolation_and_live_tail |  |
| `TestAModernClientPollsAndStreamsEvents` | e2e/events_test.go:19 |  |  |  | check-only |  | scripts/test_app.py App.test_events_stream_does_not_consume_private_mail |  |
| `TestMermwikiSourcesFootnotesAndLinks` | e2e/mermwiki_test.go:26 |  |  |  | check-only |  | scripts/check_wiki.py |  |
| `TestPerformance` | e2e/perf_test.go:21 |  |  | MAIRC_PERF | opt-in |  | scripts/measure.py, scripts/test_spoke.py --measure | Compare optimized binaries on the same host. Record HTTPS separately. |
| `TestReviewTaskSurvivesRestart` | e2e/reviews_test.go:60 |  |  |  | check-only |  | scripts/test_app.py App.test_review_task_survives_two_restarts |  |
| `TestAgentsThatShareASeatAndAParentAreToldApartByTheirSession` | e2e/seat_test.go:144 |  |  |  | check-only |  | scripts/test_app.py App.test_sessions_share_a_parent_and_a_seat |  |
| `TestASessionSurvivesAMovedSeatAndADaemonRestart` | e2e/seat_test.go:180 |  |  |  | check-only |  | scripts/test_app.py App.test_sessions_share_a_parent_and_a_seat, scripts/test_app.py App.test_retention_and_reconnect |  |
| `TestTwoMachinesWithTheSameSeatAndProcessIDStayApart` | e2e/seat_test.go:212 |  |  |  | check-only |  | scripts/test_app.py App.test_shared_pid_on_distinct_hosts |  |
| `TestAnOlderClientIsServedAsBefore` | e2e/seat_test.go:244 |  |  |  | check-only |  | scripts/test_app.py App.test_legacy_process_seat_or_name |  |
| `TestThePrivateCooldownIsPerRecipient` | e2e/seat_test.go:268 |  |  |  | check-only |  | scripts/test_app.py App.test_limits_and_private_cooldown |  |
| `TestAgentsInOneSeatEachGetAndKeepTheirOwnName` | e2e/seat_test.go:310 |  |  |  | check-only |  | scripts/test_app.py App.test_sessions_share_a_parent_and_a_seat |  |
| `TestTheHubTokenIsRotatedWithoutARestart` | e2e/seat_test.go:382 |  |  |  | check-only |  | scripts/test_app.py App.test_credential_changes_while_running |  |
| `TestAReadOnlyMachineHearsButCannotSend` | e2e/seat_test.go:481 |  |  |  | check-only |  | scripts/test_app.py App.test_machine_scope_and_revocation |  |
| `TestAMachineTokenIsAddedConfinedAndRevoked` | e2e/seat_test.go:525 |  |  |  | check-only |  | scripts/test_app.py App.test_machine_scope_and_revocation, scripts/test_app.py App.test_token_modes_and_last_use |  |
| `TestSkillOverStdioAndHTTP` | e2e/skills_test.go:19 |  | 1 |  | check-only |  | scripts/test_app.py App.test_embedded_skill_and_paged_members |  |
| `TestSmokeEachInstalledCLI` | e2e/smoke_test.go:31 | smoke | 1 | MAIRC_SMOKE_ONLY | opt-in | doctor::smoke::installed_clients | scripts/smoke-cli.sh --rust | Token-spending smoke requires operator opt-in. |

### `github.com/horus14-wq/microagentIRC/internal/chat`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestSendRulesInOrderWithExactTexts` | internal/chat/chat_test.go:615 |  | 1 |  | mapped | chat::tests::send_rules_in_order_with_exact_texts |  |  |
| `TestSendUnknownNamesInOrderGiven` | internal/chat/chat_test.go:653 |  |  |  | mapped | chat::tests::send_rules_in_order_with_exact_texts |  |  |
| `TestSendCleansAndCountsRunes` | internal/chat/chat_test.go:662 |  |  |  | mapped | chat::tests::send_cleans_controls_and_counts_unicode_characters |  |  |
| `TestSendCooldown` | internal/chat/chat_test.go:680 |  |  |  | mapped | chat::tests::private_and_room_cooldowns_are_independent_and_per_recipient |  |  |
| `TestSendMultiRecipientIsOneSend` | internal/chat/chat_test.go:741 |  |  |  | mapped | chat::tests::multi_recipient_private_send_is_one_message_and_zero_cooldown_never_refuses |  |  |
| `TestZeroCooldownNeverRefuses` | internal/chat/chat_test.go:755 |  |  |  | mapped | chat::tests::multi_recipient_private_send_is_one_message_and_zero_cooldown_never_refuses |  |  |
| `TestSetName` | internal/chat/chat_test.go:767 |  |  |  | mapped | chat::tests::set_name_generates_reuses_validates_and_preserves_spelling |  |  |
| `TestSendAddressesNamesWithoutCase` | internal/chat/chat_test.go:807 |  |  |  | mapped | chat::tests::private_addresses_ignore_case_but_self_is_unknown |  |  |
| `TestReadPrivateFirstThenRoomAndMovesCursor` | internal/chat/chat_test.go:830 |  |  |  | mapped | chat::tests::read_puts_private_first_then_room_tail_and_moves_cursor |  |  |
| `TestHookPMCap` | internal/chat/chat_test.go:864 |  | 1 |  | mapped | chat::tests::hook_private_cap_notices_and_later_delivery_match_the_exact_table |  |  |
| `TestReadSkipPagesBack` | internal/chat/chat_test.go:949 |  | 1 |  | mapped | chat::tests::read_skip_pages_back_without_moving_cursor |  |  |
| `TestDroppedNoticeComesFirst` | internal/chat/chat_test.go:996 |  | 1 |  | mapped | chat::tests::dropped_private_notice_comes_first_once |  |  |
| `TestReadDoesNotLoseAPrivateMessageSentDuringTheRead` | internal/chat/chat_test.go:1042 |  |  |  | mapped | daemon::http::tests::concurrency::concurrent_private_reads_consume_the_message_once, daemon::http::tests::concurrency::readers_and_hooks_collect_every_private_message_exactly_once_under_load |  | A single owner serializes cursor commits with new sends. |
| `TestSendSucceedsAndUpdatesHookStateWhenPruneFails` | internal/chat/chat_test.go:1067 |  |  |  | mapped | chat::tests::send_succeeds_and_updates_hook_state_when_prune_fails |  |  |
| `TestCooldownNamesTheBlockingRecipient` | internal/chat/chat_test.go:1085 |  | 1 |  | mapped | chat::tests::cooldown_names_the_longest_then_alphabetical_blocker |  |  |
| `TestWhoRecentFirst` | internal/chat/chat_test.go:1138 |  |  |  | mapped | chat::tests::who_is_recent_first_and_doing_has_exact_validation |  |  |
| `TestSetDoing` | internal/chat/chat_test.go:1151 |  |  |  | mapped | chat::tests::who_is_recent_first_and_doing_has_exact_validation |  |  |
| `TestUrgentLines` | internal/chat/chat_test.go:1193 |  |  |  | mapped | chat::tests::urgent_lines_are_immediate_then_demoted_for_ten_minutes |  |  |
| `TestMachineOnLines` | internal/chat/chat_test.go:1251 |  |  |  | mapped | chat::tests::machine_is_shown_only_across_machines |  |  |
| `TestSetTopic` | internal/chat/chat_test.go:1363 |  |  |  | mapped | chat::tests::topic_posts_once_per_agent_changes_clears_and_uses_room_rules |  |  |
| `TestWhoMoreAndPrefix` | internal/chat/chat_test.go:1451 |  | 1 |  | mapped | chat::tests::who_counts_past_fifty_and_prefixes_without_case |  |  |
| `TestHookDefaultsPrivateNextEventRoomEveryTenth` | internal/chat/chat_test.go:1499 |  |  |  | mapped | chat::tests::hook_defaults_private_next_event_and_room_every_tenth |  |  |
| `TestHookRoomMentions` | internal/chat/chat_test.go:1532 |  | 1 |  | mapped | chat::tests::room_mentions_survive_skipped_history_and_reduce_the_notice |  |  |
| `TestMentions` | internal/chat/chat_test.go:1599 |  |  |  | mapped | chat::tests::mentions_match_whole_ascii_names_without_case |  |  |
| `TestHookRoomSkippedNotice` | internal/chat/chat_test.go:1625 |  | 1 |  | mapped | chat::tests::hook_skipped_notices_follow_the_exact_room_count_rules |  |  |
| `TestHookCheckPrivateEveryThree` | internal/chat/chat_test.go:1677 |  |  |  | mapped | chat::tests::private_checks_wait_for_the_configured_event_count |  |  |
| `TestHookNeverDeliversOwnRoomLines` | internal/chat/chat_test.go:1695 |  |  |  | mapped | chat::tests::hook_never_delivers_own_room_lines_and_read_clears_pending_state |  |  |
| `TestReadAfterHookShowsRoomAsHistoryAndNoPrivate` | internal/chat/chat_test.go:1708 |  |  |  | mapped | chat::tests::read_after_hook_shows_room_history_but_not_consumed_private_mail |  |  |
| `TestReadClearsHookStateSoNothingIsRedelivered` | internal/chat/chat_test.go:1724 |  |  |  | mapped | chat::tests::hook_never_delivers_own_room_lines_and_read_clears_pending_state |  |  |
| `TestHookUnnamedGetsNothing` | internal/chat/chat_test.go:1740 |  |  |  | mapped | chat::tests::hook_without_a_name_returns_nothing |  |  |
| `TestHookZeroCostWhenNothingIsDue` | internal/chat/chat_test.go:1752 |  |  |  | mapped | daemon::http::tests::seats::idle_hook_runs_no_sql_after_learning_a_session |  |  |
| `TestReloadChangesLimitsImmediately` | internal/chat/chat_test.go:1789 |  |  |  | mapped | chat::tests::reload_changes_limits_immediately |  |  |
| `TestConcurrentSendReadHook` | internal/chat/chat_test.go:1802 |  |  |  | mapped | daemon::http::tests::concurrency::readers_and_hooks_collect_every_private_message_exactly_once_under_load |  |  |
| `benchmark:BenchmarkHookEventEmpty` | internal/chat/chat_test.go:1829 |  |  |  | opt-in | daemon::http::tests::performance::measure_empty_hook_paths |  |  |
| `TestHookDoesNotRedeliverAfterADaemonRestart` | internal/chat/chat_test.go:1842 |  |  |  | mapped | chat::tests::hook_cursors_survive_chat_state_restart_and_same_name_rebind |  |  |
| `TestHookDoesNotRedeliverToANewSessionOfTheSameName` | internal/chat/chat_test.go:1866 |  |  |  | mapped | chat::tests::hook_cursors_survive_chat_state_restart_and_same_name_rebind |  |  |
| `TestEnvelopeFilters` | internal/chat/chat_test.go:1889 |  |  |  | mapped | chat::tests::envelope_filters_match_only_valid_structured_prefixes |  |  |
| `TestFilteredAfter` | internal/chat/chat_test.go:1922 |  |  |  | mapped | chat::tests::filtered_after_pages_windows_reports_more_and_detects_gaps |  |  |
| `TestFeedAfter` | internal/chat/chat_test.go:1984 |  |  |  | mapped | chat::tests::feed_after_pages_by_cursor_age_and_visibility_without_consuming |  |  |
| `TestLineNamesARoomOtherThanAll` | internal/chat/chat_test.go:2093 |  |  |  | mapped | chat::tests::line_formats_room_topic_machine_and_notice_exactly |  |  |
| `TestSendToARoom` | internal/chat/chat_test.go:2118 |  |  |  | mapped | chat::tests::sends_to_rooms_validate_join_and_enforce_caps_in_order |  |  |
| `TestRoomCooldownAndUrgentAcrossRooms` | internal/chat/chat_test.go:2186 |  |  |  | mapped | chat::tests::cooldown_and_urgent_windows_follow_the_sender_across_rooms |  |  |
| `TestPolicyRoomMembership` | internal/chat/chat_test.go:2215 |  |  |  | mapped | chat::tests::policy_hides_denied_memberships_and_preserves_them_for_unrestricted_use |  |  |
| `TestPolicyMembershipCapacity` | internal/chat/chat_test.go:2274 |  |  |  | mapped | chat::tests::policy_capacity_counts_existing_hidden_but_not_fresh_default_membership |  |  |
| `TestPolicyRoomDelivery` | internal/chat/chat_test.go:2291 |  | 1 |  | mapped | chat::tests::policy_restricts_room_delivery_but_not_private_mail |  |  |
| `TestPolicyFeed` | internal/chat/chat_test.go:2343 |  |  |  | mapped | chat::tests::policy_feeds_scan_hidden_lines_without_returning_them |  |  |
| `TestSendReservation` | internal/chat/chat_test.go:2387 |  |  |  | mapped | chat::tests::send_once_reconciles_retries_detects_conflicts_and_respects_budget, chat::tests::send_reservation_lifecycle_matches_commit_and_refund_rules |  |  |
| `TestSetNameRooms` | internal/chat/chat_test.go:2445 |  | 1 |  | mapped | chat::tests::set_name_replaces_rooms_and_joining_skips_backlog |  |  |
| `TestReadAcrossRooms` | internal/chat/chat_test.go:2511 |  |  |  | mapped | chat::tests::read_merges_room_tails_in_id_order_and_moves_each_cursor |  |  |
| `TestHookAcrossRooms` | internal/chat/chat_test.go:2568 |  |  |  | mapped | chat::tests::hook_merges_due_rooms_once_and_keeps_mentions_across_the_cap |  |  |
| `TestTopicPerRoom` | internal/chat/chat_test.go:2641 |  |  |  | mapped | chat::tests::topics_are_per_room_and_do_not_cache_unjoined_reads |  |  |
| `TestWhoRooms` | internal/chat/chat_test.go:2683 |  |  |  | mapped | chat::tests::who_lists_room_members_and_rooms_in_order |  |  |

### `github.com/horus14-wq/microagentIRC/internal/config`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestDefaultsMatchTheTable` | internal/config/config_test.go:51 |  |  |  | mapped | config::tests::defaults_match_the_table |  |  |
| `TestValidateRanges` | internal/config/config_test.go:73 |  |  |  | mapped | config::tests::validate_ranges |  |  |
| `TestValidateRejectsNonLoopbackListen` | internal/config/config_test.go:99 |  |  |  | mapped | config::tests::validate_rejects_non_loopback_listen |  |  |
| `TestHub` | internal/config/config_test.go:117 |  |  |  | mapped | config::tests::hub |  |  |
| `TestBaseURL` | internal/config/config_test.go:173 |  |  |  | mapped | config::tests::base_url_values |  |  |
| `TestSetBooleans` | internal/config/config_test.go:184 |  |  |  | mapped | config::tests::set_booleans |  |  |
| `TestGetEveryKey` | internal/config/config_test.go:211 |  |  |  | mapped | config::tests::get_every_key |  |  |
| `TestLoad` | internal/config/config_test.go:234 |  |  |  | mapped | config::tests::load_settings |  |  |
| `TestSaveRoundTripsAndIsAtomic` | internal/config/config_test.go:275 |  |  |  | mapped | config::tests::save_round_trips_and_is_atomic |  |  |
| `TestGoldenDefault` | internal/config/config_test.go:313 |  |  |  | mapped | config::tests::golden_default |  |  |
| `TestReadToken` | internal/config/config_test.go:332 |  |  |  | mapped | config::tests::read_token_file |  |  |
| `TestResolvePaths` | internal/config/config_test.go:346 |  |  |  | mapped | config::tests::resolve_paths_cases |  |  |
| `TestDataHomePerOS` | internal/config/config_test.go:388 |  | 1 |  | mapped | config::tests::data_home_per_os |  |  |
| `TestResolveHonoursMaircHomeOnEveryOS` | internal/config/config_test.go:486 |  |  |  | mapped | config::tests::data_home_per_os |  |  |
| `TestEnsureHome` | internal/config/config_test.go:504 |  |  |  | mapped | config::tests::ensure_home_cases |  |  |
| `TestRun` | internal/config/config_test.go:519 |  | 9 |  | mapped | config::tests::run_lists_and_get, config::tests::run_set_unset_usage |  |  |
| `TestLoadPolicy` | internal/config/policy_test.go:14 |  |  |  | mapped | config::policy::tests::load_policy_ok |  |  |
| `TestLoadPolicyRejectsInvalidFile` | internal/config/policy_test.go:66 |  | 1 |  | mapped | config::policy::tests::load_policy_rejects_invalid_file |  |  |
| `TestLoadPolicyRejectsDirectory` | internal/config/policy_test.go:117 |  |  |  | mapped | config::policy::tests::load_policy_rejects_directory |  |  |
| `TestMachineTokens` | internal/config/tokens_test.go:15 |  |  |  | mapped | config::tokens::tests::machine_tokens |  |  |
| `TestMachineModes` | internal/config/tokens_test.go:76 |  |  |  | mapped | config::tokens::tests::machine_modes |  |  |
| `TestUsedRoundTrip` | internal/config/tokens_test.go:150 |  |  |  | mapped | config::tokens::tests::used_round_trip |  |  |
| `TestWriteTokenReplacesTheFileAndKeepsItPrivate` | internal/config/tokens_test.go:179 |  |  |  | mapped | config::tokens::tests::write_token_replaces_and_stays_private |  |  |
| `TestKeepPreviousHasAnEnd` | internal/config/tokens_test.go:209 |  |  |  | mapped | config::tokens::tests::keep_previous_has_an_end |  |  |

### `github.com/horus14-wq/microagentIRC/internal/daemon`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestAuditLines` | internal/daemon/audit_test.go:34 |  |  |  | mapped | daemon::http::tests::receipts::audit_log_has_a_per_hour_limit_and_never_echoes_unknown_paths |  |  |
| `TestMachineTokenLastUse` | internal/daemon/audit_test.go:108 |  |  |  | mapped | daemon::http::tests::receipts::last_use_is_hourly_except_on_token_rotation_and_never_contains_the_token | scripts/test_app.py App.test_token_modes_and_last_use |  |
| `TestTheBridgeDeliversToAPrimeAgentAgentOnce` | internal/daemon/bridge_test.go:25 |  |  |  | mapped | daemon::http::tests::seats::bridge_delivers_once_only_to_named_sessions_and_preserves_option_like_text |  |  |
| `TestPrimeAgentSendArguments` | internal/daemon/bridge_test.go:66 |  |  |  | mapped | daemon::http::tests::seats::bridge_delivers_once_only_to_named_sessions_and_preserves_option_like_text |  |  |
| `TestRun` | internal/daemon/daemon_test.go:70 |  | 2 |  | check-only |  | scripts/test_app.py App.test_daemon_lifecycle_and_refusals |  |
| `TestStalePIDFileIsRemovedOnStart` | internal/daemon/daemon_test.go:179 |  | 1 |  | mapped | daemon::http::tests::pid_cleanup_distinguishes_live_and_stale_files | scripts/test_app.py App.test_daemon_lifecycle_and_refusals |  |
| `TestADaemonDoesNotStartWhereAHubIsSet` | internal/daemon/daemon_test.go:239 |  |  |  | check-only |  | scripts/test_app.py App.test_daemon_lifecycle_and_refusals |  |
| `TestMessageReceipts` | internal/daemon/envelope_test.go:12 |  |  |  | mapped | daemon::http::tests::receipts::replay_is_free_but_obeys_the_live_role, daemon::http::tests::receipts::unique_receipts_are_scoped_by_destinations |  |  |
| `TestEventsPollOverHTTP` | internal/daemon/events_test.go:43 |  |  |  | mapped | daemon::http::tests::concurrency::concurrent_private_reads_consume_the_message_once | scripts/test_app.py App.test_events_stream_does_not_consume_private_mail |  |
| `TestEventsStreamOverHTTP` | internal/daemon/events_test.go:91 |  |  |  | mapped | daemon::http::tests::concurrency::filtered_stream_observes_revocation_and_shutdown_while_idle, daemon::http::tests::concurrency::stalled_stream_rechecks_permissions_before_queueing_the_backlog, mcp::events::tests::stream_start_and_steps_emit_backlog_events_and_heartbeat | scripts/test_app.py App.test_events_stream_does_not_consume_private_mail |  |
| `TestTailOverHTTP` | internal/daemon/events_test.go:236 |  |  |  | mapped | daemon::http::tests::tail_excludes_private_messages_and_preserves_escaping | scripts/test_app.py App.test_room_isolation_and_live_tail |  |
| `TestAuth` | internal/daemon/handler_test.go:171 |  | 2 |  | mapped | daemon::http::tests::auth_origin_method_and_notification | scripts/test_app.py App.test_http_authority_and_explicit_hook, scripts/test_app.py App.test_unauthorized_post_is_refused_before_reading_its_body |  |
| `TestMCP` | internal/daemon/handler_test.go:204 |  | 2 |  | mapped | daemon::http::tests::auth_origin_method_and_notification, daemon::http::tests::modern::modern_headers_must_match_the_body | scripts/test_app.py App.test_http_authority_and_explicit_hook |  |
| `TestHookDelivery` | internal/daemon/handler_test.go:261 |  | 1 |  | mapped | daemon::http::tests::private_delivery_and_hook_binding_survive_restart | scripts/test_app.py App.test_round_trip_and_room_frequency |  |
| `TestHookResolution` | internal/daemon/handler_test.go:305 |  | 1 |  | mapped | daemon::http::tests::seats::session_beats_process_and_seat_until_it_is_released | scripts/test_app.py App.test_legacy_process_seat_or_name |  |
| `TestAChildAgentCLIDoesNotTakeItsParentsName` | internal/daemon/handler_test.go:346 |  |  |  | mapped | daemon::sessions::tests::a_nested_process_cannot_claim_the_outer_agents_binding, daemon::sessions::tests::ambiguous_seats_and_unnamed_children_cannot_read_a_parents_mail |  |  |
| `TestHookUnnamed` | internal/daemon/handler_test.go:388 |  | 1 |  | check-only |  | scripts/test_app.py App.test_unnamed_hooks_and_topic_delivery |  |
| `TestHookTopic` | internal/daemon/handler_test.go:416 |  |  |  | check-only |  | scripts/test_app.py App.test_unnamed_hooks_and_topic_delivery, scripts/test_app.py App.test_room_isolation_and_live_tail |  |
| `TestHookEmptyTouchesNoDatabase` | internal/daemon/handler_test.go:476 |  |  |  | mapped | daemon::http::tests::seats::idle_hook_runs_no_sql_after_learning_a_session |  |  |
| `TestSeatRemembersName` | internal/daemon/handler_test.go:509 |  | 1 |  | mapped | daemon::http::tests::private_delivery_and_hook_binding_survive_restart | scripts/test_app.py App.test_retention_and_reconnect |  |
| `TestReload` | internal/daemon/handler_test.go:540 |  | 1 |  | mapped | daemon::http::tests::invalid_role_reload_never_widens_access_or_blocks_revocation, daemon::http::tests::reload_logs_applied_settings_and_keeps_last_valid_limits |  |  |
| `TestNamesKeepTheirCase` | internal/daemon/handler_test.go:577 |  |  |  | mapped | daemon::http::tests::seats::names_preserve_case_until_an_explicit_spelling_change |  |  |
| `TestStatus` | internal/daemon/handler_test.go:599 |  | 1 |  | mapped | daemon::http::tests::contract::only_the_hub_can_request_a_room_roster_and_topic | scripts/test_app.py App.test_daemon_lifecycle_and_refusals |  |
| `TestProtocolDoc` | internal/daemon/handler_test.go:639 |  |  |  | mapped | daemon::http::tests::contract::protocol_doc_lists_endpoints_headers_and_wire_examples |  |  |
| `benchmark:BenchmarkHookEmpty` | internal/daemon/handler_test.go:679 |  |  |  | opt-in | daemon::http::tests::performance::measure_empty_hook_paths |  |  |
| `TestARequestWithAnOriginIsRefused` | internal/daemon/handler_test.go:731 |  |  |  | mapped | daemon::http::tests::auth_origin_method_and_notification | scripts/test_app.py App.test_http_authority_and_explicit_hook |  |
| `TestModernHeadersMustMatchTheBody` | internal/daemon/handler_test.go:748 |  |  |  | mapped | daemon::http::tests::modern::modern_headers_must_match_the_body |  |  |
| `TestAModernRequestWithoutASessionIsItsSeat` | internal/daemon/handler_test.go:802 |  |  |  | mapped | daemon::http::tests::modern::modern_request_without_a_session_is_its_seat |  |  |
| `TestNoticeReplayAndOwnership` | internal/daemon/notices_test.go:50 |  |  |  | mapped | coord::tests::notice_register_report_poll_hook_ack_revoke, daemon::http::tests::private::notice_replay_hook_ack_revoke_and_authority |  |  |
| `TestNoticeResumeBeforeRename` | internal/daemon/notices_test.go:108 |  |  |  | mapped | coord::tests::notice_resume_rename_follows_origin, daemon::http::tests::private::notice_resume_and_rename_follow_the_live_session |  |  |
| `TestNoticeFollowsOnlyRegisteringSessionRename` | internal/daemon/notices_test.go:133 |  |  |  | mapped | coord::tests::notice_resume_rename_follows_origin, daemon::http::tests::private::notice_resume_and_rename_follow_the_live_session |  |  |
| `TestNoticesSurviveReverseSeatReconnect` | internal/daemon/notices_test.go:151 |  |  |  | mapped | daemon::http::tests::private::notice_reverse_seat_reconnect_keeps_inboxes_separate |  |  |
| `TestNoticeMachineRestrictions` | internal/daemon/notices_test.go:190 |  |  |  | mapped | daemon::http::tests::private::notice_machine_mode_revocation |  |  |
| `TestNoticeAuthorityAndReplay` | internal/daemon/notices_test.go:211 |  |  |  | mapped | daemon::http::tests::private::notice_machine_mode_revocation, daemon::http::tests::private::notice_replay_hook_ack_revoke_and_authority | scripts/test_recovery.py Recovery.test_upgrade_and_rollback |  |
| `TestNoticeTerminalRaceAndReassignment` | internal/daemon/notices_test.go:238 |  |  |  | mapped | coord::tests::notice_terminal_reports_race_atomically, daemon::http::tests::private::notice_terminal_race_and_reassignment |  |  |
| `TestNoticeQuotaAndExpiry` | internal/daemon/notices_test.go:263 |  |  |  | mapped | coord::tests::notice_update_quota_terminal_conflict_and_expiry, coord::tests::prune_removes_expired_coordination_rows, daemon::http::tests::private::notice_update_cap_and_detached_owner |  |  |
| `TestRoleReloadAndRemoval` | internal/daemon/policy_test.go:23 |  |  |  | mapped | daemon::http::tests::concurrency::stream_stops_when_role_changes, daemon::http::tests::invalid_role_reload_never_widens_access_or_blocks_revocation |  |  |
| `TestRoleBudgetAndReplay` | internal/daemon/policy_test.go:81 |  |  |  | mapped | daemon::http::tests::receipts::replay_is_free_but_obeys_the_live_role |  |  |
| `TestRoleBudgetConcurrency` | internal/daemon/policy_test.go:127 |  |  |  | mapped | daemon::http::tests::concurrency::concurrent_requests_share_a_machine_budget_and_failed_sends_are_free |  |  |
| `TestRoomStreamEndsOnRoleChange` | internal/daemon/policy_test.go:162 |  |  |  | mapped | daemon::http::tests::concurrency::stalled_stream_rechecks_permissions_before_queueing_the_backlog, daemon::http::tests::concurrency::stream_stops_when_role_changes |  |  |
| `TestRoleNoticeAndHook` | internal/daemon/policy_test.go:202 |  |  |  | mapped | daemon::http::tests::private::live_role_removal_hides_the_topic_and_revokes_notice_access, daemon::http::tests::private::notice_machine_mode_revocation |  |  |
| `TestReviewTaskNegotiation` | internal/daemon/review_tasks_test.go:85 |  |  |  | mapped | daemon::http::tests::private::tasks::task_discovery_and_validation_require_bound_credentials_and_client_support |  |  |
| `TestReviewTaskOwnershipAndCancel` | internal/daemon/review_tasks_test.go:129 |  |  |  | mapped | daemon::http::tests::private::tasks::task_retry_scope_cancellation_and_terminal_retention |  |  |
| `TestReviewTaskOutcomes` | internal/daemon/review_tasks_test.go:179 |  | 1 |  | mapped | daemon::http::tests::private::tasks::task_progress_and_terminal_outcomes_survive_a_late_cancel |  |  |
| `TestReviewTaskLivePermissions` | internal/daemon/review_tasks_test.go:217 |  |  |  | mapped | daemon::http::tests::private::tasks::task_policy_changes_apply_to_advertising_limits_and_cancellation |  |  |
| `TestReviewKeyOwnership` | internal/daemon/reviews_test.go:39 |  |  |  | mapped | daemon::http::tests::private::review_ownership_release_and_replay |  |  |
| `TestReviewLivePolicyAndBudget` | internal/daemon/reviews_test.go:87 |  |  |  | mapped | daemon::http::tests::private::review_authority_change, daemon::http::tests::private::review_send_budget |  |  |
| `TestReviewInput` | internal/daemon/reviews_test.go:132 |  |  |  | mapped | coord::tests::review_input_decoding |  |  |
| `TestAHookSessionIsLearnedAndThenResolvesByItself` | internal/daemon/seat_test.go:86 |  |  |  | mapped | daemon::http::tests::seats::session_beats_process_and_seat_until_it_is_released |  |  |
| `TestBindingsSurviveARestart` | internal/daemon/seat_test.go:127 |  |  |  | mapped | daemon::http::tests::private_delivery_and_hook_binding_survive_restart |  |  |
| `TestTheNameIsClaimedFromTheIRCNameResult` | internal/daemon/seat_test.go:157 |  |  |  | mapped | daemon::http::tests::seats::shared_process_claims_require_a_fresh_name_and_follow_renewal |  |  |
| `TestAnotherAgentCannotClaimAFreshName` | internal/daemon/seat_test.go:224 |  | 1 |  | mapped | daemon::sessions::tests::claim_requires_the_same_machine_and_process_or_the_same_seat_within_one_minute |  |  |
| `TestProcessIDsAreMatchedPerHost` | internal/daemon/seat_test.go:264 |  |  |  | check-only |  | scripts/test_app.py App.test_shared_pid_on_distinct_hosts |  |
| `TestANameRememberedUnderAnOldSeatIsAdopted` | internal/daemon/seat_test.go:291 |  |  |  | mapped | daemon::http::tests::seats::adoption_moves_a_legacy_seat_to_the_first_host_only |  |  |
| `TestARenameMovesTheBinding` | internal/daemon/seat_test.go:321 |  |  |  | mapped | daemon::http::tests::seats::inherited_session_cannot_steal_mail_and_original_binding_tracks_rename |  |  |
| `TestASecondAgentInTheSeatDoesNotTakeTheFirstOnesHook` | internal/daemon/seat_test.go:341 |  |  |  | mapped | daemon::http::tests::seats::a_second_agent_at_the_same_seat_keeps_separate_claims |  |  |
| `TestAnInheritedSessionIDDoesNotMoveTheOuterAgentsHook` | internal/daemon/seat_test.go:363 |  |  |  | mapped | daemon::http::tests::seats::inherited_session_cannot_steal_mail_and_original_binding_tracks_rename |  |  |
| `TestAShimThatKnowsItsSessionBindsIt` | internal/daemon/seat_test.go:374 |  |  |  | mapped | daemon::http::tests::seats::inherited_session_cannot_steal_mail_and_original_binding_tracks_rename |  |  |
| `TestUnusedNamesAreForgotten` | internal/daemon/seat_test.go:386 |  |  |  | mapped | daemon::http::tests::seats::pruning_keeps_recent_or_connected_agents_and_unread_recipients |  |  |
| `TestUnusedBindingsAreDropped` | internal/daemon/seat_test.go:444 |  |  |  | mapped | daemon::http::tests::seats::unused_bindings_expire_independently_of_active_ones |  |  |
| `TestASessionResolvedHookTouchesNoDatabaseWhenNothingIsDue` | internal/daemon/seat_test.go:468 |  |  |  | mapped | daemon::http::tests::seats::idle_hook_runs_no_sql_after_learning_a_session |  |  |
| `TestASecondLiveAgentInASeatGetsItsOwnSeatAndName` | internal/daemon/seat_test.go:546 |  |  |  | mapped | daemon::http::tests::concurrency::one_live_claim_wins_for_two_sessions_in_the_same_seat, daemon::http::tests::seat_is_exclusive_until_grace_expires |  |  |
| `TestANameIsFreeAgainWhenItsWatchEnds` | internal/daemon/seat_test.go:588 |  |  |  | mapped | daemon::http::tests::concurrency::watcher_disconnect_frees_seat_and_shutdown_ends_open_watch |  |  |
| `TestARestartedAgentGetsItsNameBackInItsPlace` | internal/daemon/seat_test.go:628 |  |  |  | mapped | daemon::http::tests::seat_is_exclusive_until_grace_expires | scripts/test_app.py App.test_retention_and_reconnect |  |
| `TestASeatSharedByDifferentNamesIsSkipped` | internal/daemon/seat_test.go:678 |  |  |  | mapped | daemon::http::tests::seats::a_second_agent_at_the_same_seat_keeps_separate_claims |  |  |
| `TestACodeModeClientActsAsTheAgentThatStartedIt` | internal/daemon/seat_test.go:735 |  |  |  | mapped | daemon::http::tests::seats::acting_sessions_require_the_correct_host_and_cannot_change_the_owners_name |  |  |
| `TestACodeModeClientWithoutItsAgentIsAClientOfItsOwn` | internal/daemon/seat_test.go:788 |  |  |  | mapped | daemon::http::tests::seats::acting_sessions_require_the_correct_host_and_cannot_change_the_owners_name |  |  |
| `TestACodeModeClientOnAMachineToken` | internal/daemon/seat_test.go:812 |  |  |  | mapped | daemon::http::tests::seats::acting_sessions_require_the_correct_host_and_cannot_change_the_owners_name |  |  |
| `TestParsePids` | internal/daemon/seat_test.go:827 |  |  |  | mapped | daemon::http::tests::seats::only_a_bounded_chain_of_positive_process_ids_is_accepted |  |  |
| `TestReleaseFreesANameForAnAgentThatMoved` | internal/daemon/seat_test.go:858 |  |  |  | mapped | daemon::http::tests::seats::release_refuses_live_names_and_moves_unread_mail_after_detach |  |  |
| `TestAMachineTokenActsOnlyForItsOwnMachine` | internal/daemon/tokens_test.go:66 |  |  |  | mapped | daemon::http::tests::tokens::machine_token_acts_only_for_its_own_machine |  |  |
| `TestAMachineTokensHookReadsOnlyItsOwnAgents` | internal/daemon/tokens_test.go:118 |  |  |  | mapped | daemon::http::tests::tokens::machine_tokens_hook_reads_only_its_own_agents |  |  |
| `TestTokensAreReloadedAndARevokedMachineIsOut` | internal/daemon/tokens_test.go:164 |  |  |  | mapped | daemon::http::tests::tokens::tokens_are_reloaded_and_a_revoked_machine_is_out |  |  |
| `TestAMachineTokensModeLimitsItsSends` | internal/daemon/tokens_test.go:213 |  |  |  | mapped | daemon::http::tests::tokens::machine_mode_limits_its_sends |  |  |
| `TestLoadTokensReadsModes` | internal/daemon/tokens_test.go:296 |  |  |  | mapped | daemon::http::tests::tokens::machine_mode_limits_its_sends, daemon::http::tests::tokens::unreadable_machine_mode_keeps_the_last_tokens |  |  |
| `TestAShimThatInitializesAgainKeepsItsName` | internal/daemon/tokens_test.go:334 |  |  |  | mapped | daemon::http::tests::tokens::shim_reinitialize_keeps_its_name |  |  |
| `TestStatusWho` | internal/daemon/tokens_test.go:370 |  |  |  | mapped | daemon::http::tests::contract::only_the_hub_can_request_a_room_roster_and_topic |  |  |

### `github.com/horus14-wq/microagentIRC/internal/doctor`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestHealthyCLIReportsOkAndExitsZero` | internal/doctor/doctor_test.go:47 |  |  |  | mapped | doctor::live_vectors::healthy_cli_reports_ok_and_exits_zero |  |  |
| `TestDaemonNotReachableSaysHowToStartIt` | internal/doctor/doctor_test.go:59 |  |  |  | mapped | doctor::live_vectors::daemon_not_reachable_says_how_to_start_it |  |  |
| `TestAfterInstallADaemonNotRunningYetIsNoProblem` | internal/doctor/doctor_test.go:77 |  | 1 |  | mapped | doctor::live_vectors::after_install_daemon_states |  |  |
| `TestRejectedTokenIsItsOwnFix` | internal/doctor/doctor_test.go:109 |  |  |  | mapped | doctor::live_vectors::rejected_token_is_its_own_fix |  |  |
| `TestMissingMCPEntryNamesTheInstallCommand` | internal/doctor/doctor_test.go:122 |  |  |  | mapped | doctor::live_vectors::missing_mcp_entry_names_the_install_command |  |  |
| `TestEntryPointingAtAMissingBinaryIsAFailure` | internal/doctor/doctor_test.go:133 |  |  |  | mapped | doctor::live_vectors::entry_pointing_at_a_missing_binary_is_a_failure |  |  |
| `TestRelativeEntryCommandIsAFailure` | internal/doctor/doctor_test.go:146 |  |  |  | mapped | doctor::live_vectors::relative_entry_command_is_a_failure |  |  |
| `TestHookThatPrintsWithNothingNewIsAFailure` | internal/doctor/doctor_test.go:156 |  |  |  | mapped | doctor::live_vectors::hook_that_prints_with_nothing_new_is_a_failure |  |  |
| `TestHookThatCannotRunNamesTheCommand` | internal/doctor/doctor_test.go:169 |  |  |  | mapped | doctor::live_vectors::hook_that_cannot_run_names_the_command |  |  |
| `TestMissingHookSaysDeliveryIsOff` | internal/doctor/doctor_test.go:178 |  |  |  | mapped | doctor::live_vectors::missing_hook_says_delivery_is_off |  |  |
| `TestNoHookCLIIsHealthyAndSaysWhy` | internal/doctor/doctor_test.go:192 |  |  |  | mapped | doctor::live_vectors::no_hook_cli_is_healthy_and_says_why |  |  |
| `TestUnreadableConfigIsAFailure` | internal/doctor/doctor_test.go:203 |  |  |  | mapped | doctor::live_vectors::unreadable_config_is_a_failure |  |  |
| `TestUndetectedUnconfiguredCLIIsOneLineAndNoProblem` | internal/doctor/doctor_test.go:215 |  |  |  | mapped | doctor::tests::undetected_unconfigured_is_one_line |  |  |
| `TestLiveOffersTheCheckAndSaysItSpendsTokens` | internal/doctor/doctor_test.go:226 |  |  |  | mapped | doctor::live_vectors::live_offers_the_check_and_says_it_spends_tokens |  |  |
| `TestLiveRunReachingTheDaemonIsHealthy` | internal/doctor/doctor_test.go:237 |  |  |  | mapped | doctor::live_vectors::live_run_reaching_the_daemon_is_healthy |  |  |
| `TestLiveRunThatDoesNotReachIsAFailure` | internal/doctor/doctor_test.go:262 |  |  |  | mapped | doctor::live_vectors::live_run_that_does_not_reach_is_a_failure |  |  |
| `TestLiveRunDeclinedIsSkippedNotAFailure` | internal/doctor/doctor_test.go:278 |  |  |  | mapped | doctor::live_vectors::live_run_declined_is_skipped_not_a_failure |  |  |
| `TestLiveCommandPerCLI` | internal/doctor/doctor_test.go:300 |  |  |  | mapped | doctor::live_vectors::live_command_per_cli |  |  |
| `TestLiveRunWithoutARecordedCommandIsNotCheckedAndNotAProblem` | internal/doctor/doctor_test.go:326 |  |  |  | mapped | doctor::live_vectors::live_run_without_a_recorded_command_is_not_checked |  |  |
| `TestHookNeedingApprovalIsNotPlainOk` | internal/doctor/doctor_test.go:353 |  |  |  | mapped | doctor::live_vectors::hook_needing_approval_is_not_plain_ok |  |  |
| `TestBridgedCLISaysHowChatArrives` | internal/doctor/doctor_test.go:369 |  |  |  | mapped | doctor::tests::bridge_cli_reports_no_hook |  |  |

### `github.com/horus14-wq/microagentIRC/internal/hook`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestAgyDeliversThroughInjectSteps` | internal/hook/agy_test.go:20 |  | 1 |  | mapped | hook::tests::agy_and_gemini_output_forms | scripts/test_clients.py ClientTests.test_agy_and_gemini_tables |  |
| `TestAgyJoinLineIsInjected` | internal/hook/agy_test.go:49 |  |  |  | mapped | hook::tests::agy_and_gemini_output_forms |  |  |
| `TestAgyTopicWithJoinHint` | internal/hook/agy_test.go:62 |  |  |  | mapped | hook::tests::agy_topic_with_join_hint_keeps_the_untrusted_warning |  |  |
| `TestAgyWithoutOutputLeavesChatUnread` | internal/hook/agy_test.go:74 |  |  |  | mapped | hook::tests::agy_without_output_does_not_consume_mail |  |  |
| `TestAgyAsksNothingOnOtherEvents` | internal/hook/agy_test.go:90 |  | 1 |  | mapped | hook::tests::host_delivery_filters_match_compat_rules | scripts/test_clients.py ClientTests.test_agy_and_gemini_tables |  |
| `TestAgyPrintsNothingWhenThereIsNothingNew` | internal/hook/agy_test.go:110 |  |  |  | mapped | hook::tests::every_problem_is_silent | scripts/test_clients.py ClientTests.test_agy_and_gemini_tables |  |
| `TestAgyJSONKeepsSpecialCharacters` | internal/hook/agy_test.go:122 |  |  |  | mapped | hook::tests::json_formats_keep_special_characters_unescaped | scripts/test_clients.py ClientTests.test_agy_and_gemini_tables |  |
| `TestGeminiEventsDeliverUntrustedChat` | internal/hook/gemini_test.go:12 |  | 1 |  | mapped | hook::tests::agy_and_gemini_output_forms | scripts/test_clients.py ClientTests.test_agy_and_gemini_tables |  |
| `TestGeminiOtherEventsDoNotConsume` | internal/hook/gemini_test.go:36 |  |  |  | mapped | hook::tests::host_delivery_filters_match_compat_rules | scripts/test_clients.py ClientTests.test_agy_and_gemini_tables |  |
| `TestGeminiAfterToolBindsNameAndEmptyDeliveryIsSilent` | internal/hook/gemini_test.go:54 |  |  |  | mapped | hook::tests::name_is_claimed_only_from_irc_name_results, hook::tests::stdin_session_and_claimed_name_reach_the_daemon | scripts/test_clients.py ClientTests.test_agy_and_gemini_tables |  |
| `TestDeliversOverHTTPS` | internal/hook/hook_test.go:67 |  |  |  | check-only |  | scripts/test_spoke.py Spoke.test_hook_over_https |  |
| `TestRequestCarriesTokenBodyAndEvent` | internal/hook/hook_test.go:82 |  | 1 |  | mapped | hook::tests::delivery_posts_one_exact_hook_request, hook::tests::stdin_session_precedence_and_loose_fields | scripts/test_clients.py ClientTests.test_join_and_request_precedence |  |
| `TestNilPIDsAreSentAsAnEmptyList` | internal/hook/hook_test.go:121 |  |  |  | mapped | hook::tests::request_body_is_unchanged_without_new_facts |  |  |
| `TestZeroOutputWhenNothingIsDelivered` | internal/hook/hook_test.go:147 |  | 3 |  | mapped | hook::tests::every_problem_is_silent | scripts/test_clients.py ClientTests.test_hook_silent_failures |  |
| `TestTimeoutIsHonouredAndSilent` | internal/hook/hook_test.go:183 |  |  |  | mapped | hook::tests::a_hung_daemon_times_out_without_output |  |  |
| `TestGoldenVectors` | internal/hook/hook_test.go:212 |  | 1 |  | mapped | hook::tests::golden_vectors_match_byte_for_byte |  |  |
| `TestClaudeJSONKeepsSpecialCharacters` | internal/hook/hook_test.go:250 |  |  |  | mapped | hook::tests::json_formats_keep_special_characters_unescaped |  |  |
| `TestOddStdinDoesNotBreakAnything` | internal/hook/hook_test.go:279 |  | 1 |  | mapped | hook::tests::hook_input_is_bounded_and_read_errors_discard_the_prefix, hook::tests::stdin_session_precedence_and_loose_fields | scripts/test_clients.py ClientTests.test_join_and_request_precedence |  |
| `benchmark:BenchmarkRunEmpty` | internal/hook/hook_test.go:311 |  |  |  | opt-in | hook::tests::measure_hook_client_on_empty_response |  | Measures the client separately from the process and the daemon. |
| `TestHookAsksOnlyWhenTheHostCLIDeliversAndPrintsItsForm` | internal/hook/host_test.go:16 |  | 1 |  | mapped | hook::tests::host_delivery_filters_match_compat_rules, hook::tests::suppressed_host_events_do_not_consume_mail | scripts/test_clients.py ClientTests.test_host_event_matrix |  |
| `TestJoinLineUsesTheHostForm` | internal/hook/host_test.go:72 |  |  |  | check-only |  | scripts/test_clients.py ClientTests.test_join_and_request_precedence |  |
| `TestHostFromEnvironment` | internal/hook/host_test.go:87 |  |  |  | mapped | hook::tests::host_from_environment_matches_compat_table |  |  |
| `TestSessionIDComesFromStdinThenTheEnvironment` | internal/hook/session_test.go:36 |  | 1 |  | mapped | hook::tests::stdin_session_precedence_and_loose_fields, hook::tests::stdin_session_and_claimed_name_reach_the_daemon |  |  |
| `TestTheNameIsClaimedOnlyFromAnIRCNameResult` | internal/hook/session_test.go:68 |  | 1 |  | mapped | hook::tests::name_is_claimed_only_from_irc_name_results |  |  |
| `TestTheRequestIsUnchangedWithoutTheNewFacts` | internal/hook/session_test.go:110 |  |  |  | mapped | hook::tests::request_body_is_unchanged_without_new_facts |  |  |

### `github.com/horus14-wq/microagentIRC/internal/identity`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestHostName` | internal/identity/host_test.go:13 |  | 1 |  | mapped | identity::tests::host_names_and_seat_round_trip |  |  |
| `TestHostSeatRoundTrip` | internal/identity/host_test.go:35 |  |  |  | mapped | identity::tests::host_names_and_seat_round_trip |  |  |
| `TestSessionIDs` | internal/identity/host_test.go:74 |  |  |  | mapped | identity::tests::session_id_rules |  |  |
| `TestOwnSeats` | internal/identity/host_test.go:114 |  |  |  | mapped | identity::tests::own_seat_suffixes_are_removed_repeatedly |  |  |
| `TestPrimeAgentSessionComesOnlyFromTheKernel` | internal/identity/host_test.go:141 |  |  |  | mapped | identity::tests::prime_agent_session_comes_only_from_kernel |  |  |
| `TestPIDAlive` | internal/identity/identity_alive_test.go:20 |  |  |  | mapped | identity::tests::live_identity_probes_agree_with_a_fresh_parent_and_a_reaped_child, identity::tests::pid_liveness_uses_fake_platform_probes_only |  |  |
| `TestParseStatPpid` | internal/identity/identity_proc_test.go:7 | linux |  |  | mapped | identity::tests::stat_parser_accepts_parentheses_in_command |  |  |
| `TestControllingTTYSmoke` | internal/identity/identity_proc_test.go:21 | linux |  |  | mapped | identity::tests::linux_probes_use_injected_reads_and_validate_ttys, identity::tests::live_identity_probes_agree_with_a_fresh_parent_and_a_reaped_child |  |  |
| `TestSeatSourcesAndPrecedence` | internal/identity/identity_test.go:17 |  |  |  | mapped | identity::tests::seat_sources_and_precedence |  |  |
| `TestSeatLongValueIsCutWithHash` | internal/identity/identity_test.go:38 |  |  |  | mapped | identity::tests::long_seat_is_cut_with_hash |  |  |
| `TestAncestors` | internal/identity/identity_test.go:60 |  |  |  | mapped | identity::tests::ancestors_match_go_walk |  |  |
| `TestParentOfLive` | internal/identity/identity_test.go:92 |  |  |  | mapped | identity::tests::live_identity_probes_agree_with_a_fresh_parent_and_a_reaped_child, identity::tests::windows_parent_table_checks_reuse_and_missing_parents |  |  |
| `TestSeatIgnoresInheritedClaudeVariables` | internal/identity/identity_test.go:105 |  |  |  | mapped | identity::tests::inherited_claude_variables_never_become_the_seat |  |  |
| `TestParentInChecksWhatWindowsDoesNotGuarantee` | internal/identity/parents_test.go:5 |  | 1 |  | mapped | identity::tests::windows_parent_table_checks_reuse_and_missing_parents |  |  |
| `TestAncestorsOverAWindowsTable` | internal/identity/parents_test.go:50 |  |  |  | mapped | identity::tests::windows_ancestors_stop_where_the_snapshot_stops_vouching |  |  |
| `TestParsePpid` | internal/identity/ps_parse_test.go:9 |  | 1 |  | mapped | identity::tests::ps_parsers_match_go_tables |  |  |
| `TestParseTTY` | internal/identity/ps_parse_test.go:37 |  | 1 |  | mapped | identity::tests::ps_parsers_match_go_tables |  |  |
| `TestParentOfReadsTheCommand` | internal/identity/ps_parse_test.go:65 |  |  |  | mapped | identity::tests::macos_ps_glue_asks_the_exact_questions, identity::tests::ps_parsers_match_go_tables |  |  |
| `TestControllingTTYReadsTheCommand` | internal/identity/ps_parse_test.go:89 |  |  |  | mapped | identity::tests::macos_ps_glue_asks_the_exact_questions, identity::tests::ps_parsers_match_go_tables |  |  |

### `github.com/horus14-wq/microagentIRC/internal/install`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestInstallOnAMachineWithManyCLIs` | internal/install/acceptance_test.go:157 |  |  |  | mapped | install::acceptance::install_on_a_machine_with_many_clis | scripts/test_install.py Installer.test_all_clients_install_idempotent_and_uninstall |  |
| `TestInstallOnAMachineWithManyCLIsAndOneCorruptFile` | internal/install/acceptance_test.go:241 |  |  |  | mapped | install::tests::invalid_json_file_skips_cli_with_problem | scripts/test_install.py Installer.test_corrupt_devin_skips_only_devin |  |
| `TestUninstallLeavesNoBackupsAndNoStubs` | internal/install/backup_test.go:36 |  |  |  | mapped | install::acceptance::uninstall_leaves_no_backups_and_no_stubs | scripts/test_install.py Installer.test_all_clients_install_idempotent_and_uninstall |  |
| `TestUninstallKeepsACreatedFileTheUserFilledIn` | internal/install/backup_test.go:82 |  |  |  | mapped | install::acceptance::uninstall_keeps_a_created_file_the_user_filled_in | scripts/test_install.py Installer.test_receipt_backups_restore_and_keep_user_edits |  |
| `TestDetectionSetsUpWhatIsPresentAndSkipsTheRest` | internal/install/clis_test.go:50 |  | 1 |  | mapped | install::clis::tests::detect_uses_path_then_dirs | scripts/test_install.py Installer.test_detection_and_jsonc_precedence |  |
| `TestOnlyNamesAnUnknownCLI` | internal/install/clis_test.go:89 |  |  |  | mapped | install::status::go_vectors::check_names_gives_install_usage_error |  |  |
| `TestDryRunShowsTheDiffAndWritesNothing` | internal/install/clis_test.go:96 |  |  |  | mapped | install::tests::dry_run_writes_nothing | scripts/test_install.py Installer.test_dry_run_and_decline |  |
| `TestDecliningTheConfirmationWritesNothing` | internal/install/clis_test.go:125 |  |  |  | mapped | install::tests::declined_confirm_changes_nothing |  |  |
| `TestJSONWriterNestedEntry` | internal/install/clis_test.go:156 |  |  |  | mapped | install::json::tests::nested_entry_preserves_user_fields_and_prunes_empty_containers |  |  |
| `TestEveryRowMergesIdempotentlyAndUninstallsExactly` | internal/install/clis_test.go:200 |  | 1 |  | mapped | install::acceptance::every_client_merges_and_restores_existing_files_in_both_scopes | scripts/test_install.py Installer.test_all_clients_install_idempotent_and_uninstall |  |
| `TestNewRowsWriteTheirDocumentedEntry` | internal/install/clis_test.go:254 |  | 1 |  | mapped | install::acceptance::fresh_install_matches_golden_files_for_both_scopes | scripts/test_install.py Installer.test_project_scope_all_documented_entries |  |
| `TestBlockWriter` | internal/install/clis_test.go:278 |  |  |  | mapped | install::block::tests::apply_block_inserts_and_is_idempotent, install::block::tests::apply_block_uninstall_removes_block_keeps_rest, install::block::tests::foreign_conflict_is_a_problem, install::block::tests::user_lines_inside_block_are_kept |  |  |
| `TestTOMLRowsWriteTheBlock` | internal/install/clis_test.go:351 |  |  |  | mapped | install::block::tests::apply_block_inserts_and_is_idempotent | scripts/test_install.py Installer.test_project_scope_all_documented_entries |  |
| `TestFallbackSnippetsMatchSkill` | internal/install/clis_test.go:369 |  |  |  | mapped | install::clis::tests::fallback_snippets_match_skill |  |  |
| `TestEveryRowInstallsTheSkillInItsOwnFolder` | internal/install/clis_test.go:381 |  | 1 |  | mapped | install::clis::tests::every_row_installs_the_skill_in_its_own_folder |  |  |
| `TestSkillFileInstallReplaceAndUninstall` | internal/install/clis_test.go:417 |  | 1 |  | mapped | install::json::tests::skill_install_replace_and_uninstall_preserves_originals |  |  |
| `TestNoHookRowsWriteTheFallbackSnippet` | internal/install/clis_test.go:472 |  |  |  | mapped | install::clis::tests::fallback_snippets_match_skill | scripts/test_install.py Installer.test_fallback_and_user_restore |  |
| `TestOpenCodeRow` | internal/install/clis_test.go:500 |  |  |  | mapped | install::acceptance::opencode_install_moves_the_legacy_entry, install::clis::tests::opencode_prefers_jsonc_and_project_plugins | scripts/test_install.py Installer.test_detection_and_jsonc_precedence, scripts/test_install.py Installer.test_project_scope_all_documented_entries |  |
| `TestAntigravityHooks` | internal/install/clis_test.go:530 |  |  |  | check-only |  | scripts/test_install.py Installer.test_antigravity_hooks_and_project_skip |  |
| `TestAntigravityRow` | internal/install/clis_test.go:588 |  |  |  | mapped | install::clis::tests::agy_is_user_scope_only | scripts/test_install.py Installer.test_antigravity_hooks_and_project_skip |  |
| `TestCodexGetsTheHookTheApprovalLineAndTheNote` | internal/install/clis_test.go:607 |  |  |  | mapped | install::json::tests::codex_notice_hook_and_fallback_follow_install_lifecycle, install::status::go_vectors::statuses_carries_the_hook_notice |  |  |
| `TestGrokAndDevinGetTheirOwnHookWithoutClaudeCode` | internal/install/clis_test.go:645 |  |  |  | check-only |  | scripts/test_install.py Installer.test_grok_devin_events_and_project |  |
| `TestSymlinkedConfigStaysALink` | internal/install/clis_test.go:715 |  |  |  | mapped | install::target::tests::symlink_writes_through_to_target |  |  |
| `TestPiInstallNamesTheTrustStep` | internal/install/clis_test.go:738 |  |  |  | check-only |  | scripts/test_install.py Installer.test_pi_variant_probe_and_path_detection |  |
| `TestPiInstallOmitsTrustStepForTypeScriptPi` | internal/install/clis_test.go:749 |  |  |  | check-only |  | scripts/test_install.py Installer.test_pi_variant_probe_and_path_detection |  |
| `TestPiVariant` | internal/install/clis_test.go:781 |  | 1 |  | mapped | install::clis::tests::pi_variant_probes_version | scripts/test_install.py Installer.test_pi_variant_probe_and_path_detection |  |
| `TestOpenCodeInstallMovesTheLegacyEntry` | internal/install/clis_test.go:814 |  | 1 |  | mapped | install::acceptance::opencode_install_moves_the_legacy_entry |  |  |
| `TestJSONEditsKeepTheUsersFormatting` | internal/install/format_test.go:11 |  | 1 |  | mapped | install::json::tests::formatted_json_insertions_preserve_style_and_restore_bytes |  |  |
| `TestHookEditsKeepTheUsersFormatting` | internal/install/format_test.go:65 |  |  |  | mapped | install::json::tests::formatted_hook_edits_restore_user_bytes |  |  |
| `TestRenderRoundTripsTheFile` | internal/install/format_test.go:95 |  |  |  | mapped | install::ordered::tests::parse_render_round_trip_preserves_bytes |  |  |
| `TestGeminiInstallMergeStatusAndUninstall` | internal/install/gemini_test.go:11 |  | 1 |  | mapped | install::acceptance::gemini_install_merge_status_and_uninstall |  |  |
| `TestGeminiDetectionAndShellPaths` | internal/install/gemini_test.go:82 |  |  |  | mapped | install::clis::tests::gemini_detection_distinguishes_antigravity_and_quotes_shell_paths |  |  |
| `TestFreshInstallMatchesGoldenFilesForBothScopes` | internal/install/install_test.go:86 |  | 1 |  | mapped | install::acceptance::fresh_install_matches_golden_files_for_both_scopes |  |  |
| `TestMergeKeepsOtherContentInOrderAndUninstallRestoresIt` | internal/install/install_test.go:171 |  |  |  | mapped | install::acceptance::merge_keeps_other_content_in_order_and_uninstall_restores_it |  |  |
| `TestInstallIsIdempotent` | internal/install/install_test.go:220 |  |  |  | mapped | install::acceptance::repeated_install_is_byte_identical |  |  |
| `TestANewBinaryPathUpdatesOurEntriesInPlace` | internal/install/install_test.go:234 |  |  |  | mapped | install::acceptance::new_binary_path_updates_our_entries_in_place |  |  |
| `TestUninstallOfFilesWeCreatedRemovesThem` | internal/install/install_test.go:250 |  |  |  | mapped | install::acceptance::uninstall_of_files_we_created_removes_them |  |  |
| `TestBackupIsWrittenOnceAndNeverOverwritten` | internal/install/install_test.go:272 |  |  |  | mapped | install::acceptance::backup_is_written_once_and_never_overwritten | scripts/test_install.py Installer.test_receipt_backups_restore_and_keep_user_edits |  |
| `TestInvalidJSONIsReportedAndNothingIsTouched` | internal/install/install_test.go:298 |  |  |  | mapped | install::acceptance::invalid_json_is_reported_and_nothing_touched |  |  |
| `TestPrintMatchesGoldenAndWritesNoFile` | internal/install/install_test.go:316 |  |  |  | mapped | install::acceptance::print_matches_golden_and_writes_no_file |  |  |
| `TestUsageErrorsReturnTwo` | internal/install/install_test.go:329 |  | 1 |  | mapped | install::acceptance::usage_errors_return_two | scripts/test_app.py App.test_cli_usage_and_config |  |
| `TestOneBadFileSkipsOnlyItsCLI` | internal/install/install_test.go:362 |  |  |  | mapped | install::tests::invalid_json_file_skips_cli_with_problem |  |  |
| `TestOpenCodePluginDeliversWhatTheHookPrints` | internal/install/opencode_plugin_unix_test.go:17 | unix |  |  | check-only |  | scripts/test_plugins.py Plugins.test_opencode |  |
| `TestOpenCodeInstallWritesAndRemovesThePlugin` | internal/install/opencode_plugin_unix_test.go:112 | unix |  |  | mapped | install::acceptance::opencode_install_moves_the_legacy_entry | scripts/test_plugins.py Plugins.test_opencode |  |
| `TestPiExtensionDeliversWhatTheHookPrints` | internal/install/pi_extension_unix_test.go:17 | unix |  |  | check-only |  | scripts/test_plugins.py Plugins.test_pi |  |
| `TestPlatformHookPathsAndMerge` | internal/install/platform_test.go:13 |  | 1 |  | mapped | install::json::tests::windows_hook_commands_cover_every_client_target_and_scope, install::platform_hook_paths_and_merge | scripts/test_plugins.py Plugins.test_shell_path_and_removal |  |
| `TestHookOwnershipDoesNotRemoveUnrelatedCommands` | internal/install/platform_test.go:119 |  |  |  | mapped | install::acceptance::is_our_hook_rejects_unrelated_commands |  |  |
| `TestWindowsHookFormForEveryTarget` | internal/install/platform_test.go:147 |  |  |  | mapped | install::json::tests::windows_hook_commands_cover_every_client_target_and_scope |  |  |
| `TestInstallReplacesAnOldExecFormHook` | internal/install/platform_test.go:191 |  |  |  | mapped | install::json::tests::windows_legacy_exec_hook_is_replaced_once_per_event |  |  |
| `TestDryRunShowsNoHookArgs` | internal/install/platform_test.go:218 |  |  |  | mapped | install::json::tests::dry_run_hook_files_use_command_form_without_hook_args |  |  |
| `TestHookOwnershipForms` | internal/install/platform_test.go:236 |  | 1 |  | mapped | install::tests::hook_ownership_forms |  |  |
| `TestAgentPluginManifests` | internal/install/plugin_test.go:14 |  |  |  | mapped | install::clis::tests::agent_plugin_manifests_follow_stdio_schema |  |  |
| `TestSkillNameMatchesItsDirectory` | internal/install/plugin_test.go:88 |  |  |  | mapped | install::clis::tests::skill_frontmatter_names_match_directory_names |  |  |
| `TestQuotedHookExecutesTheLiteralPOSIXPath` | internal/install/shell_unix_test.go:13 | !windows |  |  | check-only |  | scripts/test_plugins.py Plugins.test_shell_path_and_removal |  |
| `TestStatusesReportsWhatInstallWrote` | internal/install/status_test.go:34 |  |  |  | mapped | install::status::go_vectors::statuses_reports_what_install_wrote |  |  |
| `TestStatusesSeesAnUnconfiguredCLI` | internal/install/status_test.go:54 |  |  |  | mapped | install::status::go_vectors::statuses_sees_an_unconfigured_cli |  |  |
| `TestStatusesReadsTheTOMLBlockCommand` | internal/install/status_test.go:68 |  |  |  | mapped | install::status::tests::statuses_block_format_detects_toml_entry, install::status::go_vectors::statuses_reads_escaped_windows_toml_path |  |  |
| `TestStatusesSeesTheFallbackInstructionFile` | internal/install/status_test.go:86 |  |  |  | mapped | install::status::go_vectors::statuses_sees_the_fallback_instruction_file |  |  |
| `TestStatusesReportsAnUnparsableConfig` | internal/install/status_test.go:99 |  |  |  | mapped | install::status::go_vectors::statuses_reports_an_unparsable_config |  |  |
| `TestStatusesHonoursOnlyAndLeavesUndetectedCLIsOut` | internal/install/status_test.go:108 |  |  |  | mapped | install::status::go_vectors::statuses_honours_only_and_leaves_undetected_clis_out |  |  |
| `TestStatusesFindsAProjectScopeFile` | internal/install/status_test.go:123 |  |  |  | mapped | install::status::go_vectors::statuses_finds_a_project_scope_file |  |  |
| `TestStatusesReadsOpenCodeCommandArray` | internal/install/status_test.go:133 |  |  |  | mapped | install::status::go_vectors::statuses_reads_opencode_command_array |  |  |
| `TestTOMLStringRoundTrips` | internal/install/status_test.go:156 |  |  |  | mapped | install::block::tests::toml_string_round_trip, install::status::go_vectors::toml_string_round_trips |  |  |
| `TestStatusesOnlyNamesExactlyTheCLIsAskedFor` | internal/install/status_test.go:173 |  |  |  | mapped | install::status::go_vectors::check_names_gives_install_usage_error |  |  |
| `TestStatusesCarriesTheHookNotice` | internal/install/status_test.go:190 |  |  |  | mapped | install::status::go_vectors::statuses_carries_the_hook_notice |  |  |

### `github.com/horus14-wq/microagentIRC/internal/mcp`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestVectors` | internal/mcp/mcp_test.go:110 |  | 1 |  | mapped | mcp::tests::legacy_vectors_match_byte_for_byte |  |  |
| `TestModernVectors` | internal/mcp/mcp_test.go:145 |  | 1 |  | mapped | mcp::tests::modern_vectors_match_bytes_and_status |  |  |
| `TestModernRefusals` | internal/mcp/mcp_test.go:176 |  |  |  | mapped | mcp::tests::modern_refusals_are_exact |  |  |
| `TestInspect` | internal/mcp/mcp_test.go:216 |  |  |  | mapped | mcp::tests::inspect_modern_triple_and_header_mismatch |  |  |
| `TestToolListBytesIsTheVectorResult` | internal/mcp/mcp_test.go:242 |  |  |  | mapped | mcp::tests::tool_list_bytes_is_vector_result |  |  |
| `TestCallPassesRawArgumentsAndTheSession` | internal/mcp/mcp_test.go:260 |  |  |  | mapped | mcp::tests::call_passes_raw_arguments_and_the_mutable_session |  |  |
| `TestMissingArgumentsMeansEmptyObject` | internal/mcp/mcp_test.go:292 |  |  |  | mapped | mcp::tests::missing_arguments_means_empty_object |  |  |
| `TestInitializeAnswersThisRevision` | internal/mcp/mcp_test.go:314 |  |  |  | mapped | mcp::tests::initialize_always_answers_legacy_revision |  |  |
| `TestCallWithoutANameIsInvalidParams` | internal/mcp/mcp_test.go:327 |  |  |  | mapped | mcp::tests::call_without_a_name_is_invalid_params |  |  |
| `TestNotificationsAnswerNothingButRequestsAlwaysDo` | internal/mcp/mcp_test.go:341 |  |  |  | mapped | mcp::tests::malformed_requests_and_notifications_follow_id_shape |  |  |
| `TestInvalidRequestsEchoNullID` | internal/mcp/mcp_test.go:368 |  |  |  | mapped | mcp::tests::malformed_requests_and_notifications_follow_id_shape |  |  |
| `fuzz:FuzzHandle` | internal/mcp/mcp_test.go:387 |  | seed loops/calls: 1 |  | mapped | mcp::tests::fuzz_seeds_never_produce_invalid_json, mcp::tests::generated_requests_and_arbitrary_bytes_never_produce_invalid_json |  | A deterministic corpus combines the original seeds, random bytes and mutated requests. Set MAIRC_FUZZ_CASES for longer runs. |
| `TestInstructionsSayChatIsNotTheUser` | internal/mcp/mcp_test.go:412 |  |  |  | mapped | mcp::tests::instructions_are_short_and_warn_that_chat_is_not_the_user |  |  |
| `TestEventVectors` | internal/mcp/mcp_test.go:512 |  | 1 |  | mapped | mcp::events::tests::event_vectors_match_byte_for_byte |  |  |
| `TestEventRefusals` | internal/mcp/mcp_test.go:534 |  | 1 |  | mapped | mcp::events::tests::event_refusals_and_feed_limits_are_exact |  |  |
| `TestFilteredEvents` | internal/mcp/mcp_test.go:611 |  |  |  | mapped | mcp::events::tests::filtered_polls_and_streams_drain_empty_pages |  |  |
| `TestStream` | internal/mcp/mcp_test.go:669 |  |  |  | mapped | mcp::events::tests::stream_start_and_steps_emit_backlog_events_and_heartbeat |  |  |
| `TestStreamEnds` | internal/mcp/mcp_test.go:728 |  | 2 |  | mapped | daemon::http::tests::concurrency::filtered_stream_observes_revocation_and_shutdown_while_idle, daemon::http::tests::concurrency::stalled_stream_rechecks_permissions_before_queueing_the_backlog, mcp::events::tests::stream_start_refuses_before_any_frame_and_from_now_is_active_only | scripts/test_clients.py ClientTests.test_stream_cancel_and_server_end |  |
| `TestEffectiveLimitsHonorTokenRestrictions` | internal/mcp/resources_test.go:29 |  |  |  | mapped | mcp::resources::tests::effective_limits_honor_read_only_recipients_and_policy |  |  |
| `TestPolicyLimitsAndRoomResources` | internal/mcp/resources_test.go:46 |  |  |  | mapped | mcp::resources::tests::db_backed_room_topic_and_members_resources_match_views, mcp::resources::tests::empty_recipient_policy_denies_private_messages_even_without_a_token_limit, mcp::resources::tests::room_resources_enforce_normalized_policy_and_audit_denial |  |  |
| `TestPolicyRejectsDisallowedEventFilters` | internal/mcp/resources_test.go:67 |  |  |  | mapped | mcp::events::tests::room_policy_denies_filtered_room_events_and_records_audit, mcp::events::tests::stream_start_enforces_room_policy_before_reading |  |  |
| `TestPolicyDenialsAreAudited` | internal/mcp/resources_test.go:88 |  |  |  | mapped | mcp::events::tests::room_policy_denies_filtered_room_events_and_records_audit, mcp::resources::tests::room_resources_enforce_normalized_policy_and_audit_denial |  |  |
| `TestBundledSkillProtocol` | internal/mcp/skills_test.go:15 |  |  |  | mapped | mcp::skills::tests::bundled_skill_manifest_get_and_resource_are_embedded, mcp::skills::tests::foreign_or_empty_skill_uris_are_invalid_params, mcp::skills::tests::resource_templates_fallback_is_empty_and_cacheable |  |  |
| `TestModernTypedResultsAndAnnotations` | internal/mcp/typed_test.go:11 |  |  |  | mapped | mcp::tests::modern_typed_results_annotations_and_output_schemas |  |  |
| `TestModernCooldownStructuredContent` | internal/mcp/typed_test.go:52 |  |  |  | mapped | mcp::tests::modern_cooldown_errors_keep_typed_seconds |  |  |
| `TestModernOutputSchemasDescribeReceiptsAndCooldowns` | internal/mcp/typed_test.go:71 |  |  |  | mapped | mcp::tests::modern_typed_results_annotations_and_output_schemas |  |  |

### `github.com/horus14-wq/microagentIRC/internal/names`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestValid` | internal/names/names_test.go:12 |  |  |  | mapped | names::tests::valid_names_match_go_table |  |  |
| `TestCheck` | internal/names/names_test.go:52 |  |  |  | mapped | names::tests::check_returns_exact_invalid_error |  |  |
| `TestKey` | internal/names/names_test.go:63 |  |  |  | mapped | names::tests::key_lowercases_ascii |  |  |
| `TestGenerateScripted` | internal/names/names_test.go:92 |  |  |  | mapped | names::tests::generate_scripted_name |  |  |
| `TestGenerateCollisions` | internal/names/names_test.go:105 |  | 4 |  | mapped | names::tests::generate_returns_taken_error_unchanged, names::tests::generate_stops_after_one_thousand_collisions, names::tests::generate_widens_after_collision_thresholds |  |  |
| `TestGenerateAllValid` | internal/names/names_test.go:168 |  |  |  | mapped | names::tests::generated_names_are_valid |  |  |

### `github.com/horus14-wq/microagentIRC/internal/shim`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestReviewCredentialScope` | internal/shim/shim_test.go:19 |  |  |  | mapped | shim::tests::review_credential_scope_matches_go_table |  |  |
| `TestReviewCredentialDoesNotFollowRedirect` | internal/shim/shim_test.go:62 |  |  |  | mapped | shim::tests::review_credential_does_not_follow_redirect |  |  |
| `TestReviewCredentialForwardedByStdio` | internal/shim/shim_test.go:81 |  |  |  | mapped | shim::tests::review_credential_scope_matches_go_table | scripts/test_clients.py ClientTests.test_stdio_forwarding_and_review_scope, scripts/test_clients.py ClientTests.test_stdio_review_without_key |  |
| `TestForwardsInitializeThenToolsList` | internal/shim/shim_test.go:182 |  |  |  | mapped | shim::tests::forwards_initialize_then_tools_list |  |  |
| `TestNotificationWritesNothing` | internal/shim/shim_test.go:220 |  |  |  | mapped | shim::tests::notifications_write_nothing |  |  |
| `TestStartsDaemonWhenDown` | internal/shim/shim_test.go:234 |  |  |  | mapped | shim::tests::starts_the_daemon_when_health_fails |  |  |
| `TestDaemonNeverComesUp` | internal/shim/shim_test.go:258 |  |  |  | mapped | shim::tests::daemon_never_coming_up_gets_the_exact_error, shim::tests::unavailable_echoes_the_raw_id_bytes | scripts/test_clients.py ClientTests.test_stdio_unavailable_echoes_raw_ids_not_notifications |  |
| `TestStructuredSendDoesNotReplayAcrossSessions` | internal/shim/shim_test.go:292 |  |  |  | mapped | shim::tests::structured_send_is_not_replayed_across_a_session_restart |  |  |
| `TestDaemonRestartReinitializes` | internal/shim/shim_test.go:312 |  |  |  | mapped | shim::tests::daemon_restart_reinitializes_and_retries_an_idempotent_request |  |  |
| `TestBigLinePasses` | internal/shim/shim_test.go:349 |  |  |  | mapped | shim::tests::one_mib_line_passes_byte_for_byte |  |  |
| `TestInvalidJSONForwarded` | internal/shim/shim_test.go:369 |  |  |  | mapped | shim::tests::invalid_json_is_forwarded_as_bytes |  |  |
| `TestEOFReturnsNil` | internal/shim/shim_test.go:383 |  |  |  | mapped | shim::tests::eof_and_a_final_line_without_newline_are_clean |  |  |
| `TestTheShimWatchesItsSessionAndKeepsTheSeatItWasGiven` | internal/shim/shim_test.go:400 |  |  |  | mapped | shim::tests::reinitialize_reuses_the_seat_the_daemon_assigned | scripts/test_clients.py ClientTests.test_stdio_legacy_and_reinitialize |  |
| `TestAChangedTokenIsPickedUpOnA401` | internal/shim/shim_test.go:464 |  |  |  | mapped | shim::tests::unauthorized_rereads_a_rotated_token_once, shim::tests::unchanged_token_is_not_retried_after_unauthorized |  |  |
| `TestForwardsOverHTTPS` | internal/shim/shim_test.go:501 |  |  |  | check-only |  | scripts/test_spoke.py Spoke.test_shim_over_https |  |
| `TestUnreachableHubIsAnUnavailableDaemon` | internal/shim/shim_test.go:545 |  |  |  | mapped | shim::tests::daemon_never_coming_up_gets_the_exact_error |  |  |
| `TestAModernClientGetsASessionTheShimOpens` | internal/shim/shim_test.go:562 |  |  |  | mapped | shim::tests::modern_client_gets_the_shims_own_initialize_first | scripts/test_clients.py ClientTests.test_stdio_forwarding_and_review_scope |  |
| `TestAnEventStreamRunsBesideTheLoop` | internal/shim/shim_test.go:687 |  | 1 |  | mapped | shim::tests::cancelled_stream_writes_no_unavailable_error, shim::tests::event_stream_runs_beside_the_line_loop | scripts/test_clients.py ClientTests.test_stream_runs_beside_requests_and_stdin_end, scripts/test_clients.py ClientTests.test_stream_cancel_and_server_end |  |

### `github.com/horus14-wq/microagentIRC/internal/store`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestDatabaseFilesArePrivate` | internal/store/private_unix_test.go:14 | unix | 1 |  | mapped | store::tests::file_backed_store_keeps_data_and_pragmas |  |  |
| `TestReviewDurableReplay` | internal/store/reviews_test.go:65 |  |  |  | mapped | coord::tests::review_bind_invite_respond_inbox |  |  |
| `TestReviewTransitions` | internal/store/reviews_test.go:126 |  | 1 |  | mapped | coord::tests::review_bind_invite_respond_inbox, coord::tests::review_terminal_transitions_and_progress_quota |  |  |
| `TestReviewAuthorization` | internal/store/reviews_test.go:179 |  |  |  | mapped | coord::tests::review_bind_invite_respond_inbox, coord::tests::review_self_invite_and_denied_allow |  |  |
| `TestReviewRevocation` | internal/store/reviews_test.go:224 |  | 1 |  | mapped | coord::tests::review_revoke_binding_denies_everything |  |  |
| `TestReviewBudgetAndRace` | internal/store/reviews_test.go:269 |  |  |  | mapped | coord::tests::review_budget_denial_is_atomic_under_race, coord::tests::review_respond_and_cancel_race_consistently, daemon::http::tests::private::review_send_budget |  |  |
| `TestReviewTaskBindingAndAuthorization` | internal/store/reviews_test.go:314 |  |  |  | mapped | coord::tests::review_task_cancel_active_and_expiry_projection |  |  |
| `TestReviewTaskCancelIsIdempotentWithoutBudgetOrReceipt` | internal/store/reviews_test.go:362 |  | 1 |  | mapped | coord::tests::review_task_cancel_active_and_expiry_projection |  |  |
| `TestReviewTaskCancelRacesWithCompletion` | internal/store/reviews_test.go:412 |  |  |  | mapped | coord::tests::review_respond_and_cancel_race_consistently |  |  |
| `TestReviewQuotas` | internal/store/reviews_test.go:466 |  |  |  | mapped | coord::tests::review_live_policy_and_quota_bounds, coord::tests::review_terminal_transitions_and_progress_quota, daemon::http::tests::private::review_active_quota |  |  |
| `TestReviewRetainedLimit` | internal/store/reviews_test.go:494 |  |  |  | mapped | coord::tests::prune_removes_expired_coordination_rows, coord::tests::review_live_policy_and_quota_bounds |  |  |
| `TestHookSessionBindings` | internal/store/store_test.go:26 |  |  |  | mapped | store::tests::hook_session_bindings_survive_reopen_and_prune_by_last_use |  |  |
| `TestPrivateSince` | internal/store/store_test.go:62 |  |  |  | mapped | store::tests::private_since_is_per_recipient_and_inclusive |  |  |
| `TestMoveSeat` | internal/store/store_test.go:104 |  | 1 |  | mapped | store::tests::move_and_upsert_seats_follow_the_shared_place_contract |  |  |
| `TestUpsertAgent` | internal/store/store_test.go:177 |  | 1 |  | mapped | store::tests::agents_rebind_caselessly_and_keep_machine_from_seat, store::tests::move_and_upsert_seats_follow_the_shared_place_contract |  |  |
| `TestNoticeUpgradePreservesDetachedOwner` | internal/store/store_test.go:294 |  |  |  | mapped | coord::tests::migrate_is_idempotent, coord::tests::notice_routes_survive_db_reopen, daemon::http::tests::private::notice_update_cap_and_detached_owner |  |  |
| `TestReleaseName` | internal/store/store_test.go:321 |  |  |  | mapped | store::tests::bindings_move_release_and_prune_without_losing_unread_mail, store::tests::release_keeps_unread_mail_for_the_next_holder |  |  |
| `TestPruneAgents` | internal/store/store_test.go:356 |  |  |  | mapped | store::tests::bindings_move_release_and_prune_without_losing_unread_mail, store::tests::doing_is_caseless_persistent_clearable_and_pruned_with_the_agent |  |  |
| `TestAgentLookupsAndTimes` | internal/store/store_test.go:392 |  |  |  | mapped | store::tests::agent_lookup_pagination_prefixes_and_send_times_are_exact |  |  |
| `TestPrivateMessagesAreDeliveredOnce` | internal/store/store_test.go:481 |  |  |  | mapped | store::tests::private_mail_is_unread_once_then_settled, store::tests::private_messages_deduplicate_recipients_and_are_delivered_once |  |  |
| `TestRoomReads` | internal/store/store_test.go:539 |  |  |  | mapped | store::tests::room_reads_cursors_counts_and_topics_match_the_store_contract |  |  |
| `TestUnreadPMsLimit` | internal/store/store_test.go:642 |  |  |  | mapped | store::tests::unread_private_limit_pages_new_arrivals_and_exact_limits |  |  |
| `TestMessagesAfterAndMessageIDs` | internal/store/store_test.go:688 |  |  |  | mapped | store::tests::messages_after_and_event_window_keep_invisible_ids |  |  |
| `TestPrune` | internal/store/store_test.go:778 |  | 1 |  | mapped | store::tests::pruning_uses_age_count_rooms_and_unread_rules |  |  |
| `TestCountPruneWaitsForTheReader` | internal/store/store_test.go:848 |  |  |  | mapped | store::tests::count_prune_waits_for_every_recipient_but_age_does_not |  |  |
| `TestGroupMessageWaitsForEveryRecipient` | internal/store/store_test.go:875 |  |  |  | mapped | store::tests::count_prune_waits_for_every_recipient_but_age_does_not |  |  |
| `TestUnreadCeilingDropsTheOldestAndCountsThem` | internal/store/store_test.go:926 |  |  |  | mapped | store::tests::unread_overflow_drops_oldest_and_reports_count_once |  |  |
| `TestOpenMakesAnOldDatabaseCompareNamesWithoutCase` | internal/store/store_test.go:965 |  |  |  | mapped | store::tests::old_database_is_moved_to_rooms_and_caseless_tables_once |  |  |
| `TestOpenAddsNewAgentColumnsToAnOldDatabase` | internal/store/store_test.go:1042 |  |  |  | mapped | store::tests::old_agent_rows_gain_status_columns_and_keep_defaults |  |  |
| `TestMessageMachine` | internal/store/store_test.go:1074 |  |  |  | mapped | store::tests::messages_keep_the_machine_the_sender_had_when_sent |  |  |
| `TestSetDoing` | internal/store/store_test.go:1142 |  |  |  | mapped | store::tests::doing_is_caseless_persistent_clearable_and_pruned_with_the_agent |  |  |
| `TestTopic` | internal/store/store_test.go:1180 |  |  |  | mapped | store::tests::prune_keeps_each_room_and_its_topic_independently, store::tests::room_reads_cursors_counts_and_topics_match_the_store_contract |  |  |
| `TestRoomsAreKeptApart` | internal/store/store_test.go:1210 |  |  |  | mapped | store::tests::rooms_are_kept_apart_and_room_lists_are_ordered |  |  |
| `TestJoinLeaveAndRoomList` | internal/store/store_test.go:1304 |  |  |  | mapped | store::tests::room_reads_cursors_counts_and_topics_match_the_store_contract, store::tests::rooms_are_kept_apart_and_room_lists_are_ordered |  |  |
| `TestPruneKeepsEachRoomsLinesAndTopics` | internal/store/store_test.go:1374 |  | 1 |  | mapped | store::tests::prune_keeps_each_room_and_its_topic_independently |  |  |
| `TestOpenMovesAOneRoomDatabaseIntoRooms` | internal/store/store_test.go:1433 |  | 1 |  | mapped | store::tests::one_room_database_moves_lines_cursors_and_topic_once |  |  |
| `TestFileBackedStoreKeepsItsData` | internal/store/store_test.go:1515 |  |  |  | mapped | store::tests::file_backed_store_keeps_data_and_pragmas |  |  |
| `TestConcurrentUse` | internal/store/store_test.go:1555 |  |  |  | mapped | daemon::http::tests::concurrency::readers_and_hooks_collect_every_private_message_exactly_once_under_load |  | Eight clients share a serialized SQLite owner. |
| `TestParseQueries` | internal/store/store_test.go:1624 |  |  |  | mapped | store::tests::parses_every_named_statement, store::tests::query_parser_rejects_empty_and_duplicate_statements |  |  |
| `benchmark:BenchmarkInsertRoom` | internal/store/store_test.go:1660 |  |  |  | opt-in | daemon::http::tests::performance::measure_file_backed_store |  |  |
| `benchmark:BenchmarkSendAndPrune` | internal/store/store_test.go:1680 |  |  |  | opt-in | daemon::http::tests::performance::measure_file_backed_store |  |  |
| `benchmark:BenchmarkHasUnreadPM` | internal/store/store_test.go:1707 |  |  |  | opt-in | daemon::http::tests::performance::measure_file_backed_store |  |  |
| `TestFileURI` | internal/store/store_test.go:1735 |  |  |  | mapped | store::tests::file_backed_store_keeps_data_and_pragmas, store::tests::uri_significant_characters_in_database_paths_are_literal |  |  |

### `github.com/horus14-wq/microagentIRC/internal/tools`

| case | file:line | tags | subtests | gates | status | rust | check | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `TestMachinePolicySendRestrictions` | internal/tools/policy_test.go:20 |  |  |  | mapped | tools::tests::irc_send_token_restrictions_and_policy_are_prechecked, tools::tests::machine_policy_matrix_and_unicode_room_classification_are_exact |  |  |
| `TestStructuredResults` | internal/tools/structured_test.go:11 |  | 1 |  | mapped | tools::tests::structured_results_have_exact_modern_shapes, tools::tests::who_structured_entries_rooms_and_topic_timestamp_are_exact |  |  |
| `TestStructuredCooldown` | internal/tools/structured_test.go:38 |  |  |  | mapped | tools::tests::cooldown_errors_have_typed_seconds |  |  |
| `TestToolsVerbatimAndOrdered` | internal/tools/tools_test.go:120 |  |  |  | mapped | tools::tests::tool_catalogue_is_byte_stable |  |  |
| `TestErrorsPassThroughVerbatim` | internal/tools/tools_test.go:151 |  |  |  | mapped | tools::tests::chat_errors_pass_through_verbatim |  |  |
| `TestBadArguments` | internal/tools/tools_test.go:163 |  |  |  | mapped | tools::tests::bad_arguments_and_unknown_fields_match_go_decoding |  |  |
| `TestEmptyAndNullArgsMeanEmptyObjectAndUnknownFieldsAreIgnored` | internal/tools/tools_test.go:192 |  |  |  | mapped | tools::tests::bad_arguments_and_unknown_fields_match_go_decoding, tools::tests::irc_name_decodes_leniently_and_rejects_wrong_types |  |  |
| `TestIrcName` | internal/tools/tools_test.go:201 |  |  |  | mapped | tools::tests::irc_name_decodes_leniently_and_rejects_wrong_types, tools::tests::irc_name_rooms_doing_and_session_binding_match_go |  |  |
| `TestIrcNameHeldByAnother` | internal/tools/tools_test.go:222 |  |  |  | mapped | tools::tests::irc_name_acting_and_held_checks_precede_store |  |  |
| `TestIrcNameActing` | internal/tools/tools_test.go:252 |  |  |  | mapped | tools::tests::irc_name_acting_and_held_checks_precede_store, tools::tests::rooms_replacement_empty_split_invalid_capacity_and_acting_match_go |  |  |
| `TestIrcNameRooms` | internal/tools/tools_test.go:276 |  | 1 |  | mapped | tools::tests::rooms_replacement_empty_split_invalid_capacity_and_acting_match_go |  |  |
| `TestIrcSendRecipients` | internal/tools/tools_test.go:326 |  |  |  | mapped | tools::tests::recipients_split_commas_and_ascii_space_then_trim_unicode_space, tools::tests::send_recipient_splitting_demotion_and_idle_read_contract |  |  |
| `TestIrcSendLimit` | internal/tools/tools_test.go:354 |  |  |  | mapped | tools::tests::irc_send_token_restrictions_and_policy_are_prechecked |  |  |
| `TestIdleReadReplyIsTwoTokens` | internal/tools/tools_test.go:391 |  |  |  | mapped | tools::tests::send_recipient_splitting_demotion_and_idle_read_contract |  |  |
| `TestIrcReadFormatting` | internal/tools/tools_test.go:407 |  |  |  | mapped | tools::tests::irc_read_formats_nothing_pm_rooms_and_skip |  |  |
| `TestIrcWho` | internal/tools/tools_test.go:443 |  |  |  | mapped | tools::tests::irc_who_formats_entries_topics_rooms_and_more |  |  |
| `TestIrcSendTopic` | internal/tools/tools_test.go:492 |  |  |  | mapped | tools::tests::irc_send_reports_topics_demotion_and_bad_arguments |  |  |
| `TestIrcSendDemoted` | internal/tools/tools_test.go:525 |  |  |  | mapped | tools::tests::irc_send_reports_topics_demotion_and_bad_arguments, tools::tests::send_recipient_splitting_demotion_and_idle_read_contract |  |  |
| `TestIrcNameDoing` | internal/tools/tools_test.go:543 |  | 1 |  | mapped | tools::tests::doing_set_clear_keep_and_validation_order_match_go |  |  |
| `TestResultsAreBareText` | internal/tools/tools_test.go:585 |  |  |  | mapped | tools::tests::bare_results_do_not_expose_json_or_trailing_newline |  |  |
| `TestToolsListSizeAndGolden` | internal/tools/tools_test.go:618 |  |  | MAIRC_UPDATE_GOLDEN | mapped | tools::tests::tool_catalogue_is_byte_stable |  |  |

## Opt-in and platform-gated cases

- `github.com/horus14-wq/microagentIRC/cmd/mairc::TestDetachRequestsJobBreakaway` — tags: windows
- `github.com/horus14-wq/microagentIRC/cmd/mairc::TestReviewKeyUnixPermissions` — tags: !windows
- `github.com/horus14-wq/microagentIRC/e2e::TestPerformance` — env: MAIRC_PERF
- `github.com/horus14-wq/microagentIRC/e2e::TestSmokeEachInstalledCLI` — tags: smoke, env: MAIRC_SMOKE_ONLY
- `github.com/horus14-wq/microagentIRC/internal/identity::TestParseStatPpid` — tags: linux
- `github.com/horus14-wq/microagentIRC/internal/identity::TestControllingTTYSmoke` — tags: linux
- `github.com/horus14-wq/microagentIRC/internal/install::TestOpenCodePluginDeliversWhatTheHookPrints` — tags: unix
- `github.com/horus14-wq/microagentIRC/internal/install::TestOpenCodeInstallWritesAndRemovesThePlugin` — tags: unix
- `github.com/horus14-wq/microagentIRC/internal/install::TestPiExtensionDeliversWhatTheHookPrints` — tags: unix
- `github.com/horus14-wq/microagentIRC/internal/install::TestQuotedHookExecutesTheLiteralPOSIXPath` — tags: !windows
- `github.com/horus14-wq/microagentIRC/internal/store::TestDatabaseFilesArePrivate` — tags: unix
- `github.com/horus14-wq/microagentIRC/internal/tools::TestToolsListSizeAndGolden` — env: MAIRC_UPDATE_GOLDEN
