//! What of the runtime's shared state the orders of a test see (testing 8.10):
//! for each function that compiled code calls, what it touches that another
//! task may see, or why it needs no touch. An order is one of what its tasks
//! touch, so a function that shared something and touched nothing would have
//! `--schedules all` say that it tried every order when it did not.

use super::tests::others;
use super::*;
use crate::hir::{NATIVES, NativeTy, Touches, touches};
use std::collections::BTreeMap;

/// What the function itself touches, in a step of its own.
const TOUCHES: &[(&str, &str)] = &[
    ("what the compiler tells it before a call", "goes outside shares"),
    (
        "the clock, under a deadline, as it asks whether to stop",
        "cancelled panic_held tasks_cancelled unwinding unwinding_later",
    ),
    ("the places of the limits its task is in", "spawn"),
    ("the channel, as its last sender or receiver goes", "receiver_release sender_release"),
    ("the map it makes, with each value it puts there", "shared_map_from"),
    (
        "what the stream it is over is of, as it lets go of it",
        "json_reader json_reader_release json_stream_reader json_writer_release msgpack_stream_writer",
    ),
    ("what the tasks it runs or ends do", "library_stop main test_members"),
    ("the word, in one step", "atomic_add atomic_exchange atomic_load atomic_store atomic_swap"),
    ("the lock, taken and let go of", "sync_await sync_lock sync_unlock"),
    ("the places left", "permit_release semaphore_acquire "),
    ("who came", "barrier_wait"),
    (
        "the collection",
        "shared_array_exchange shared_array_get shared_array_length shared_array_set shared_array_snapshot \
         shared_map_exchange shared_map_get shared_map_insert shared_map_length shared_map_remove \
         shared_map_snapshot shared_queue_get shared_queue_length shared_queue_pop shared_queue_push \
         shared_queue_snapshot shared_stack_get shared_stack_length shared_stack_pop shared_stack_push \
         shared_stack_snapshot",
    ),
    (
        "the channel, and the arm of a `select` that can go on",
        "channel_close channel_closed channel_offer channel_receive channel_receive_timeout channel_send \
         select",
    ),
    (
        "the task, as it ends or is cancelled, and the group it is in",
        "group_add group_cancel group_length group_next group_release group_settle group_take join_cancel \
         join_detach join_release join_wait join_wait_timeout",
    ),
    (
        "the clock",
        "clock_advance clock_end clock_settle deadline_remaining sleep time_now time_unix time_utc_now unix_millis within_enter",
    ),
    ("the value, until a task computed it", "context_field"),
    (
        "the turn to read, or to pass a piece on",
        "json_fail json_field json_integer json_next json_next_event json_raw json_several \
         json_skip json_text json_where",
    ),
];

/// What touches nothing of what tasks share, with why.
const NOTHING: &[(&str, &str)] = &[
    ("It is the task's own list of the limits it is in.", "tasks_limit_enter tasks_limit_leave"),
    ("A mark on a permit that the task alone has.", "permit_keep"),
    (
        "It works out a number.",
        "json_is_int math_acos math_asin math_atan math_ceil math_cos math_exp math_floor math_ln math_log10 \
         math_log2 math_round math_round_away math_sin math_sqrt math_tan math_trunc",
    ),
    ("The program starts, with no other task yet.", "start"),
    (
        "A build of tests says so before it (`codegen.rs`, `goes`), when its end may be seen: it closes a channel, waits for a task, empties a `WeakRef`, or lets go of a value that does.",
        "array_release box_next box_release fn_release map_release \
         native_release ref_release reflect_release shared_array_release \
         shared_map_release shared_queue_release shared_stack_release stream_release sync_release",
    ),
    (
        "It reads what it is given, or the running task's own, and makes a value of its own.",
        "base64_check base64_decode base64_encode bytes_eq cbor_parse cbor_writer char_ascii char_case \
         char_category char_code char_from char_is char_script char_valid counter crc32 crypto_generate \
         crypto_hash_password crypto_hkdf crypto_open crypto_pbkdf2 crypto_public crypto_seal crypto_sign \
         crypto_verify crypto_verify_password csv_check csv_fields deflate float_parse float_to_int128 gzip \
         hash_digest hasher hex_check hex_decode hex_encode html_escape html_unescape image_adjust \
         image_blank image_blur image_change image_colors image_encode image_exif image_failure \
         image_from_pixels image_info image_overlay image_pixel image_pixels image_read image_size image_tone \
         image_too_large inflate int128_divide int128_multiply int128_to_float int_from_bytes int_parse \
         int_pow int_radix int_text int_text_into int_to_bytes json_parse_float json_parse_int \
         json_writer limit_ceiling limit_counted limit_deeper limit_passed math_atan2 math_class \
         math_cycled_f32 math_cycled_f64 math_dot_at_f32 math_dot_at_f64 math_dot_f32 math_dot_f64 math_fma \
         math_hypot math_pow math_sum_f32 math_sum_f64 msgpack_parse msgpack_writer path_is_absolute \
         path_join path_key path_part path_steps pb_reader pb_writer random_bytes random_mix reflect_index \
         reflect_is reflect_name reflect_quote regex_capture_count regex_capture_index regex_capture_name \
         regex_check_input regex_compile regex_error_kind regex_error_limit regex_error_offset regex_escape \
         regex_find regex_is_match regex_pattern regex_replace regex_slice regex_whole_match sb_adopt \
         sb_adopt_region sb_array sb_bool sb_char sb_datetime sb_duration sb_f32 sb_f64 sb_finish sb_finish_shown sb_i64 \
         sb_int128 sb_join sb_left sb_line_too_large sb_map sb_os_error sb_process_error sb_quoted sb_shown sb_start \
         sb_start_in sb_start_region sb_start_region_growing sb_str sb_u64 str_append str_append_int str_at \
         str_byte_outside str_cmp str_copy_out str_decode str_eq str_find str_free str_from_bytes \
         str_from_chars str_get str_hash str_length str_release str_release_at str_replace str_retain \
         str_slice str_slice_checked str_test str_to_bytes str_transform template_parse \
         text_between text_byte_at text_collate text_collator text_count text_currency_digits \
         text_currency_symbol text_find_in text_find_last text_fixed text_float text_int text_is_float \
         text_is_normalized text_lines text_lower text_normalize text_number_symbols text_parse_float \
         text_plural_rules text_repeat text_scalar_at text_split text_trim text_upper text_words time_names \
         time_utc toml_parse toml_writer unpack unpack_failed unpack_too_large unpacked url_check url_decode \
         url_encode yaml_outline yaml_outline_error yaml_outline_numbers yaml_outline_paths \
         yaml_outline_properties yaml_parse yaml_writer zstd",
    ),
    (
        "It makes something no other task has yet, or takes its own end of it.",
        "array_new array_new_in array_reserved barrier_new box_new box_new_in channel_new fn_in fn_new \
         fn_new_in group_new io_buffer_new io_buffer_writer io_discard io_reader \
         json_stream_writer map_empty_one map_new pack_writer pipe pipe_reader \
         pipe_writer ref_new reflect_box semaphore_new sender_new shared_array_from \
         shared_queue_from shared_stack_from sync_new tasks_limit tee unpack_reader",
    ),
    (
        "A value: a task changes one that others hold only in a copy of its own.",
        "array_arith array_assign_slice array_check_region array_clear array_concat array_contains array_eq \
         array_insert array_pop array_push array_push_in array_remove_at array_repeat array_reserve \
         array_reserve_in array_retain array_slice array_slice_checked array_sorted_ints array_sorted_strings \
         array_unique box_unique deque_pop_front deque_push map_clear map_entry map_eq map_find map_insert \
         map_len map_position map_remove map_retain map_unique",
    ),
    (
        "One more reference to what the task holds one of, which no other can see.",
        "box_retain fn_retain handle_retain sender_copy weak_new weak_retain",
    ),
    (
        "Its end frees memory alone.",
        "barrier_release box_free c_string_free clock_release fn_let_go io_buffer_release memory_release regex_release \
         semaphore_release weak_release",
    ),
    (
        "The running task's own: how it unwinds, its `defer`s, what a `recover` caught, its labels, its contexts, and whether it was cancelled, which it asks in a step of its own.",
        "cancel_return cancelled_in_wait caught_bool caught_code caught_count caught_float \
         caught_int caught_key caught_kind caught_location caught_message caught_stack caught_text \
         context_get context_logged context_restore context_set context_shows contexts_activate \
         contexts_capture defer_end defer_pop defer_push defers_ran diagnostics_stack error_number \
         labels_push labels_restore panic panic_bool panic_code panic_float panic_int panic_name \
         panic_report panic_restage panic_text panic_unwind panic_values panic_values_unwind recover_catch \
         recover_end recover_enter recover_leave recover_unread spawn_detached sync_value tasks_checkpoint \
         unwind_hold unwind_pass unwind_resume unwind_return unwinding_own view_left within_catch \
         within_leave",
    ),
    ("The region, which is one task's.", "region_alloc region_leave region_reset regions_set_up"),
    ("The virtual clock of a test, which moves only while no task of it can run.", "clock_begin "),
    ("A counter or a gauge by its name, the same whoever asks for it first.", "metric"),
    (
        "What the program has from its start.",
        "context_computed context_register context_unread contexts_registered coverage_start cpu cpu_has cpu_versions \
         init live live_args_done live_free live_object live_transfer meta_bytes \
         meta_request meta_respond meta_step metrics_watch site source_roots \
         tasks_needs_detached trace zone_abbreviation zone_known zone_local zone_offset zone_resolve",
    ),
    ("The system's, new each time, whatever the tasks do.", "entropy"),
    (
        "What is written to the report of the test, to its output or for a tool, which no task reads.",
        "allocations_since allocations_start bench_end bench_next bench_start cut debug_array debug_failed \
         debug_line debug_map debug_returned debug_state debug_table debug_to debug_view debug_viewed \
         dump_table dump_to fuzz_begin fuzz_compare \
         fuzz_compare_text fuzz_encoded fuzz_end fuzz_failed fuzz_input fuzz_invalid fuzz_next fuzz_replaying \
         fuzz_seed gc_edge keep keep_numbers keep_registers model_recording model_report report_error \
         test_attach test_error test_log test_snapshot test_start test_tags test_where",
    ),
    (
        "Memory that `unsafe` code shares, which no order sees (testing 8.10).",
        "c_string memory_allocate memory_bytes memory_c_string memory_from_c_chars memory_from_c_string \
         memory_store",
    ),
    (
        "Whose code is C's, or its call of the program's: `foreign_enter` said that it is outside.",
        "c_variadic callback foreign_leave",
    ),
];

/// Those of `NOTHING` that only a static executable of Linux has.
const STATIC: [&str; 2] = ["init", "start"];

/// Told by the compiler before the call too (`codegen::runtime::Rt::outside`):
/// what is outside of the program, where no order is tried whole.
const OUTSIDE: [&str; 3] = ["env_", "fs_", "process_"];

fn outside(symbol: &str, name: &str) -> bool {
    NATIVES.iter().any(|native| native.symbol == symbol && native.outside())
        || OUTSIDE.iter().any(|prefix| name.starts_with(prefix))
        || matches!(name, "console_read_line" | "foreign_enter")
}

/// The functions that say to a test's orders that a thing is touched. What a
/// task touches of its own, whether it was cancelled, is another matter
/// (`task_touched`): a function that asks that alone shares nothing else.
fn tells(raw: &str) -> bool {
    ["tells", "tells_apart"].iter().any(|name| shown(raw) == format!("tondo_runtime::tasks::orders::{name}"))
}

/// Each function that compiled code calls has one answer: the compiler tells
/// what it shares before the call, or that it reaches outside, or it is in one
/// of the tables above. The machine code of this `tondo`'s runtime, and of the
/// others', says that those of `TOUCHES` do and that no other does.
#[test]
fn each_function_says_what_tasks_share_in_it() {
    says_what_is_shared("this `tondo`", &crate::driver::runtime_archive().unwrap());
    for (target, runtime) in others() {
        says_what_is_shared(&target, &runtime);
    }
}

fn says_what_is_shared(target: &str, runtime: &[u8]) {
    let (isa, _, functions, _) = read(runtime).unwrap();
    let mut callees = callees(isa, &functions);
    // A panic's way out and a wait of its own touch what they need, and so does the
    // program's end, which gives what C held its cancel or its time.
    let ends = ["tasks::ending::end_all", "tasks::ending::frees_from_c"];
    for apart in ["panics::record", "tasks::orders::task_touched"].into_iter().chain(ends) {
        let apart = format!("tondo_runtime::{apart}");
        assert!(callees.keys().any(|f| shown(f) == apart), "the runtime of {target} has no `{apart}`");
        callees.retain(|f, _| shown(f) != apart);
    }
    assert!(callees.keys().any(|f| tells(f)), "the runtime of {target} has no `tells`");
    let returning = returning(isa, &functions);
    let telling = reaching(&functions, &callees, &returning, tells);
    let mut listed: BTreeMap<&str, usize> = BTreeMap::new();
    let mut touching = Vec::new();
    for (table, touch) in [(TOUCHES, true), (NOTHING, false)] {
        for name in table.iter().flat_map(|(_, names)| names.split_whitespace()) {
            *listed.entry(name).or_default() += 1;
            touch.then(|| touching.push(name));
        }
    }
    let (mut unanswered, mut twice, mut silent, mut unsaid) = (vec![], vec![], vec![], vec![]);
    for function in &functions {
        let symbol = shown(&function.name);
        let symbol = symbol.trim_start_matches('_');
        let Some(name) = symbol.strip_prefix("tondo_rt_") else { continue };
        let answers = listed.remove(name).unwrap_or_default()
            + usize::from(touches(symbol).is_some())
            + usize::from(outside(symbol, name));
        match answers {
            0 => unanswered.push(name.to_string()),
            1 => {}
            _ => twice.push(name.to_string()),
        }
        let tells_it = telling.contains(&function.name);
        if touching.contains(&name) && !tells_it {
            silent.push(name.to_string());
        } else if NOTHING.iter().any(|(_, names)| names.split_whitespace().any(|other| other == name)) && tells_it {
            unsaid.push(path_to(&function.name, &callees, &telling, &returning, tells).join(" → "));
        }
    }
    STATIC.iter().for_each(|name| _ = listed.remove(name));
    assert!(
        unanswered.is_empty() && twice.is_empty() && silent.is_empty() && unsaid.is_empty() && listed.is_empty(),
        "in the runtime of {target}, for the orders of a test (testing 8.10):\n\
         functions that nothing says what they share of, for `TOUCHES` once they touch it (`tasks::uses`, \
         `tasks::reads`), `hir::touches` for the compiler to tell it before the call, or `NOTHING`, with why: \
         {unanswered:?}\nwith two answers: {twice:?}\nof `TOUCHES`, that touch nothing: {silent:?}\nof `NOTHING`, \
         that touch something: {unsaid:#?}\nand names that are no function: {listed:?}"
    );
    // What the compiler tells of a native is an object it is given.
    for native in NATIVES.iter().filter(|native| !native.outside()) {
        let first = native.receiver.or(native.params.first().copied());
        // A counter's number is its address.
        let counter = native.symbol.starts_with("tondo_rt_metric_") && first == Some(NativeTy::Int);
        if let Some((Touches::Changes | Touches::Reads, _)) = touches(native.symbol) {
            assert!(
                counter || matches!(first, Some(NativeTy::Object | NativeTy::JsonWriter)),
                "`hir::touches` tells the first argument of `{}`, which is {first:?}",
                native.symbol
            );
        }
    }
}
