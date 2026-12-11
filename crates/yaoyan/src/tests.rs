//! Host tests for the Yaoyan compiler and VM.
//!
//! Every source string below is written in the vernacular surface language:
//! a definition is `定 名字 为 值 。`, a call is `以 参数 问 名字`, blocks close
//! with `至此`, tasks close with `办 毕`, and integers are Chinese numerals. No
//! test may put a Latin letter into a program.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::bytecode;
use crate::format;
use crate::{CaptureHost, MapLoader, RunOutcome, Vm, compile_source};

fn run_host(
    source: &str,
    loader: &mut MapLoader,
    host: &mut CaptureHost,
) -> Result<RunOutcome, String> {
    let program = compile_source(source, loader).map_err(|error| error.to_string())?;
    Vm::new(program)
        .run(host)
        .map_err(|error| error.to_string())
}

fn run_with(source: &str, loader: &mut MapLoader) -> Result<(Vec<String>, RunOutcome), String> {
    let mut host = CaptureHost::new();
    host.ticks = 1234;
    let outcome = run_host(source, loader, &mut host)?;
    Ok((host.lines, outcome))
}

fn run(source: &str) -> (Vec<String>, RunOutcome) {
    run_with(source, &mut MapLoader::new()).expect("程序应当运行成功")
}

fn error(source: &str) -> String {
    match run_with(source, &mut MapLoader::new()) {
        Ok(_) => String::from("程序意外成功"),
        Err(error) => error,
    }
}

#[test]
fn prints_integer_arithmetic_with_precedence() {
    let (lines, outcome) = run("言 以 二 加 三 乘 四 减 一 问 转文 。");
    assert_eq!(lines, ["十三"]);
    assert_eq!(outcome.status, 0);
    assert!(!outcome.exited);
}

#[test]
fn concatenates_text_and_converts_integers() {
    let (lines, _) =
        run("定 名字 为 「爻言」 。\n言 「你好 」 加 名字 加 「 」 加 以 七 问 转文 。");
    assert_eq!(lines, ["你好 爻言 七"]);
}

#[test]
fn text_literals_span_lines_without_escapes() {
    let (lines, _) = run("言 「第一行\n第二行」 。");
    assert_eq!(lines, ["第一行\n第二行"]);
}

#[test]
fn numerals_are_written_the_way_prose_writes_them() {
    let (lines, _) = run("言 以 一百零五 加 负 十五 问 转文 。");
    assert_eq!(lines, ["九十"]);
}

#[test]
fn tasks_return_values_and_recurse() {
    let (lines, _) = run("立 阶乘 之 事 ， 需 数 ， 如此 办 ：\n\
             倘若 数 不大于 一 ：\n\
                 答 以 一 。\n\
             否则 ：\n\
                 答 以 数 乘 以 数 减 一 问 阶乘 。\n\
             至此 。\n\
         办 毕 。\n\
         定 结果 为 以 十 问 阶乘 。\n\
         言 以 结果 问 转文 。");
    assert_eq!(lines, ["三百六十二万八千八百"]);
}

#[test]
fn branches_select_one_path() {
    let (lines, _) = run("定 数 为 九 。\n\
         倘若 数 取余 二 等于 零 ：\n\
             言 「偶数」 。\n\
         否则 ：\n\
             言 「奇数」 。\n\
         至此 。");
    assert_eq!(lines, ["奇数"]);
}

#[test]
fn loops_accumulate_and_assign() {
    let (lines, _) = run("定 甲 为 零 。\n\
         定 总和 为 零 。\n\
         但凡 甲 小于 五 尚 立 ， 便 反复 如此 ：\n\
             改 甲 为 甲 加 一 。\n\
             改 总和 为 总和 加 甲 。\n\
         至此 。\n\
         言 以 总和 问 转文 。");
    assert_eq!(lines, ["十五"]);
}

#[test]
fn no_is_not_truthy_and_not_is_a_value() {
    let (lines, _) = run("倘若 否 ：\n\
             言 「错误」 。\n\
         否则 ：\n\
             言 「正确」 。\n\
         至此 。\n\
         言 以 非 否 问 转文 。");
    assert_eq!(lines, ["正确", "一"]);
}

#[test]
fn unsure_is_the_third_truth_value() {
    let (lines, _) = run("言 以 未定 且 否 问 转文 。\n\
         言 以 未定 且 是 问 转文 。\n\
         言 以 未定 或 是 问 转文 。\n\
         言 未定 。\n\
         倘若 未定 ：\n\
             言 「成立」 。\n\
         否则 ：\n\
             言 「不成立」 。\n\
         至此 。");
    assert_eq!(lines, ["零", "未定", "一", "未定", "不成立"]);
}

#[test]
fn modules_export_tasks_and_values_and_initialise_once() {
    let mut loader = MapLoader::new();
    loader.insert(
        "/库.爻文",
        "言 「初始化」 。\n\
         外传 定 答案 为 四十二 。\n\
         外传 立 翻倍 之 事 ， 需 甲 ， 如此 办 ：\n\
             答 以 甲 乘 二 。\n\
         办 毕 。\n",
    );
    let (lines, _) = run_with(
        "取 「/库.爻文」 之 书 为 甲库 。\n\
         取 「/库.爻文」 之 书 为 乙库 。\n\
         言 以 甲库 之 答案 问 转文 。\n\
         定 翻倍结果 为 以 二十一 问 乙库 之 翻倍 。\n\
         言 以 翻倍结果 问 转文 。",
        &mut loader,
    )
    .expect("模块程序应当运行成功");
    assert_eq!(lines, ["初始化", "四十二", "四十二"]);
}

#[test]
fn module_cycles_are_rejected_at_compile_time() {
    let mut loader = MapLoader::new();
    loader.insert("/甲.爻文", "取 「/乙.爻文」 之 书 为 乙 。\n");
    loader.insert("/乙.爻文", "取 「/甲.爻文」 之 书 为 甲 。\n");
    let message = run_with("取 「/甲.爻文」 之 书 为 甲 。", &mut loader).unwrap_err();
    assert!(message.contains("循环"), "{message}");
}

#[test]
fn ticks_and_exit_cross_the_syscall_abi() {
    let (lines, outcome) = run("言 以 问 此刻 问 转文 。\n以 七 问 退出 。");
    assert_eq!(lines, ["一千二百三十四"]);
    assert!(outcome.exited);
    assert_eq!(outcome.status, 7);
}

#[test]
fn lists_hold_values_and_mutate_in_place() {
    let (lines, _) = run("定 表 为 问 新建 。\n\
         以 表 、 一 问 添入 。\n\
         以 表 、 「二」 问 添入 。\n\
         以 表 、 零 、 十 问 改存 。\n\
         定 项数 为 以 表 问 长度 。\n\
         定 首项 为 以 表 、 零 问 取出 。\n\
         定 次项 为 以 表 、 一 问 取出 。\n\
         言 以 项数 问 转文 加 「 」 加 以 首项 问 转文 加 「 」 加 次项 。\n\
         言 以 表 、 「-」 问 连串 。");
    assert_eq!(lines, ["二 十 二", "十-二"]);
}

#[test]
fn text_bytes_are_addressable() {
    let (lines, _) = run("定 长 为 以 「你好」 问 长度 。\n\
         言 以 长 问 转文 。\n\
         言 以 以 「甲乙」 、 零 问 字节 问 转文 。\n\
         言 以 「你好世界」 、 三 、 六 问 截段 。\n\
         言 以 六十五 问 取字 。\n\
         言 以 以 「四十二」 问 认数 加 一 问 转文 。");
    assert_eq!(lines, ["六", "二百三十一", "好世", "A", "四十三"]);
}

#[test]
fn bitwise_operators_work_on_integers() {
    let (lines, _) = run("言 以 六 位与 三 问 转文 。\n\
         言 以 十二 位或 三 问 转文 。\n\
         言 以 十二 位异或 十 问 转文 。\n\
         言 以 一 左移 四 问 转文 。\n\
         言 以 二 左移 六十四 问 转文 。\n\
         言 以 负 八 右移 一 问 转文 。\n\
         言 以 位非 零 问 转文 。");
    assert_eq!(lines, ["二", "十五", "六", "十六", "二", "负四", "负一"]);
}

#[test]
fn bitwise_precedence_follows_the_prose_order() {
    // 加法 binds tighter than 移位, and 等于 binds tighter than 位或.
    let (lines, _) = run("言 以 一 左移 二 加 一 问 转文 。\n\
         言 以 二 位或 一 等于 一 问 转文 。");
    assert_eq!(lines, ["八", "三"]);
}

#[test]
fn bitwise_operators_need_integers() {
    let message = error("言 一 位与 「甲」 。");
    assert!(message.contains("位运算 不能组合"), "{message}");
    let message = error("言 位非 「甲」 。");
    assert!(message.contains("位非"), "{message}");
}

#[test]
fn buffers_hold_bytes_and_become_text() {
    let (lines, _) = run("定 缓冲 为 问 新建缓冲 。\n\
         以 缓冲 、 二百二十九 问 追加字节 。\n\
         以 缓冲 、 一百六十五 问 追加字节 。\n\
         以 缓冲 、 一百八十九 问 追加字节 。\n\
         以 缓冲 、 零 、 二百二十九 问 存字节 。\n\
         定 首 为 以 缓冲 、 零 问 取字节项 。\n\
         言 以 以 缓冲 问 长度 问 转文 。\n\
         言 以 首 问 转文 。\n\
         言 以 缓冲 问 缓冲转文 。");
    assert_eq!(lines, ["三", "二百二十九", "好"]);
}

#[test]
fn buffers_reject_non_bytes_and_broken_text() {
    let message = error(
        "定 缓冲 为 问 新建缓冲 。\n以 缓冲 、 三百 问 追加字节 。\n言 以 缓冲 问 缓冲转文 。",
    );
    assert!(message.contains("0 到 255"), "{message}");
    let message = error(
        "定 缓冲 为 问 新建缓冲 。\n以 缓冲 、 二百五十五 问 追加字节 。\n言 以 缓冲 问 缓冲转文 。",
    );
    assert!(message.contains("UTF-8"), "{message}");
}

#[test]
fn records_hold_named_fields_and_update_in_place() {
    let (lines, _) = run("物 点 有 横 、 纵 。\n\
         定 甲 为 造 点 ， 横 三 ， 纵 四 。\n\
         言 以 甲 之 横 问 转文 。\n\
         改 甲 之 横 为 五 。\n\
         言 以 甲 之 横 加 甲 之 纵 问 转文 。\n\
         言 甲 。\n\
         言 以 甲 等于 造 点 ， 横 五 ， 纵 四 问 转文 。");
    assert_eq!(lines, ["三", "九", "点〔横 五、纵 四〕", "一"]);
}

#[test]
fn records_cross_task_boundaries_and_stay_shared() {
    let (lines, _) = run("物 点 有 横 、 纵 。\n\
         立 挪动 之 事 ， 需 甲物 ， 如此 办 ：\n\
             改 甲物 之 横 为 甲物 之 横 加 一 。\n\
         办 毕 。\n\
         定 甲 为 造 点 ， 横 一 ， 纵 二 。\n\
         以 甲 问 挪动 。\n\
         言 甲 。");
    assert_eq!(lines, ["点〔横 二、纵 二〕"]);
}

#[test]
fn records_are_checked_when_they_are_made() {
    let message = error("物 点 有 横 、 纵 。\n定 甲 为 造 圆 ， 半径 一 。");
    assert!(message.contains("没有叫 `圆` 的物"), "{message}");
    let message = error("物 点 有 横 、 纵 。\n定 甲 为 造 点 ， 纵 四 ， 横 三 。");
    assert!(message.contains("字段"), "{message}");
    let message = error("物 点 有 横 、 纵 。\n定 甲 为 造 点 ， 横 三 。");
    assert!(message.contains("2 个字段"), "{message}");
    let message = error("物 点 有 横 、 横 。");
    assert!(message.contains("字段 `横` 重复"), "{message}");
}

#[test]
fn records_reject_fields_they_do_not_have() {
    let message = error(
        "物 点 有 横 、 纵 。\n定 甲 为 造 点 ， 横 三 ， 纵 四 。\n言 以 甲 之 高 问 转文 。",
    );
    assert!(message.contains("没有字段 `高`"), "{message}");
    let message = error("定 甲 为 一 。\n言 甲 之 横 。");
    assert!(message.contains("左边需要记录"), "{message}");
    let message = error("定 甲 为 一 。\n改 甲 之 横 为 二 。");
    assert!(message.contains("左边需要记录"), "{message}");
}

#[test]
fn errors_are_values_a_task_can_answer() {
    let (lines, _) = run("立 半 之 事 ， 需 数 ， 如此 办 ：\n\
             倘若 数 取余 二 等于 零 ：\n\
                 答 以 数 除以 二 。\n\
             否则 ：\n\
                 答 以 以 「不是偶数」 问 错误 。\n\
             至此 。\n\
         办 毕 。\n\
         定 甲 为 以 四 问 半 。\n\
         定 乙 为 以 三 问 半 。\n\
         言 以 甲 问 转文 。\n\
         倘若 以 乙 问 是错 ：\n\
             言 「取不到：」 加 以 乙 问 错因 。\n\
         否则 ：\n\
             言 「没有出错」 。\n\
         至此 。\n\
         言 乙 。");
    assert_eq!(lines, ["二", "取不到：不是偶数", "错误〔不是偶数〕"]);
}

#[test]
fn errors_need_a_text_reason_and_a_real_error() {
    let message = error("言 以 一 问 错误 。");
    assert!(message.contains("原因必须是文本"), "{message}");
    let message = error("言 以 一 问 错因 。");
    assert!(message.contains("需要错误值"), "{message}");
    let (lines, _) = run("言 以 一 问 是错 。\n言 以 以 「甲」 问 错误 问 是错 。");
    assert_eq!(lines, ["零", "一"]);
}

#[test]
fn read_and_arg_reach_the_host() {
    let mut host = CaptureHost::new();
    host.files
        .insert("/笔记.txt".to_string(), "内容".to_string());
    host.args.push("参数甲".to_string());
    run_host(
        "定 材料 为 以 「/笔记.txt」 问 读文 。\n言 材料 加 「 」 加 以 零 问 取参 。",
        &mut MapLoader::new(),
        &mut host,
    )
    .expect("读取程序应当运行成功");
    assert_eq!(host.lines, ["内容 参数甲"]);
}

#[test]
fn overflow_and_bounds_are_runtime_errors() {
    let message = error("定 表 为 问 新建 。\n言 以 表 、 零 问 取出 。");
    assert!(message.contains("越界"), "{message}");
    let message = error("言 以 「甲乙」 、 一 、 一 问 截段 。");
    assert!(message.contains("切断"), "{message}");
}

#[test]
fn latin_letters_are_not_part_of_the_language() {
    let message = error("以 一 问 say 。");
    assert!(message.contains("没有叫 `say` 的做法"), "{message}");
}

#[test]
fn utf8_byte_order_mark_is_ignored() {
    let (lines, _) = run("\u{feff}言 「甲」 。");
    assert_eq!(lines, ["甲"]);
}

#[test]
fn compiled_program_is_bytecode() {
    let program = compile_source("言 以 一 加 一 问 转文 。", &mut MapLoader::new())
        .expect("应当编译成功");
    assert!(!program.code.is_empty());
    assert_eq!(program.code[0], bytecode::LOAD_GLOBAL);
    assert!(program.byte_len() > 16);
    assert!(
        program
            .functions
            .iter()
            .any(|function| function.name.ends_with("之 始"))
    );
}

#[test]
fn containers_round_trip_through_the_compiler() {
    let source = "立 求和 之 事 ， 需 甲 ， 如此 办 ：\n答 以 甲 加 一 。\n办 毕 。\n\
                  言 以 以 四十一 问 求和 问 转文 。";
    let program = compile_source(source, &mut MapLoader::new()).expect("应当编译成功");
    let bytes = format::encode(&program).expect("应当编码成功");
    let decoded = format::decode(&bytes).expect("应当解码成功");
    assert_eq!(format::encode(&decoded).expect("重新编码成功"), bytes);
    let mut host = CaptureHost::new();
    Vm::new(decoded)
        .run(&mut host)
        .expect("解码后的程序应当运行成功");
    assert_eq!(host.lines, ["四十二"]);
}

#[test]
fn syntax_errors_carry_a_position() {
    let message = error("言 一");
    assert!(message.contains("这里需要 `。`"), "{message}");
    assert!(message.contains(':'), "缺少源码位置：{message}");
}

#[test]
fn unknown_names_are_rejected_before_execution() {
    let message = error("言 缺失 。");
    assert!(message.contains("未定义的名字 `缺失`"), "{message}");
}

#[test]
fn arity_mismatches_are_rejected() {
    let message = error("言 以 一 、 二 问 转文 。");
    assert!(message.contains("需要 1 个参数"), "{message}");
}

#[test]
fn division_by_zero_is_a_runtime_error() {
    let message = error("言 以 一 除以 零 问 转文 。");
    assert!(message.contains("除零"), "{message}");
}

#[test]
fn type_mismatches_are_runtime_errors() {
    let message = error("言 一 加 「甲」 。");
    assert!(message.contains("不能组合"), "{message}");
}

#[test]
fn runaway_loop_hits_the_step_limit() {
    let message = error("但凡 是 尚 立 ， 便 反复 如此 ：\n至此 。");
    assert!(message.contains("执行上限"), "{message}");
}

#[test]
fn exit_status_must_be_an_integer() {
    let message = error("以 「现在」 问 退出 。");
    assert!(message.contains("退出码必须是整数"), "{message}");
}

#[test]
fn modules_export_records_other_files_can_make() {
    let mut loader = MapLoader::new();
    loader.insert("/形.爻文", "外传 物 点 有 横 、 纵 。\n");
    let (lines, _) = run_with(
        "取 「/形.爻文」 之 书 为 形 。\n\
         定 甲 为 造 形 之 点 ， 横 三 ， 纵 四 。\n\
         言 甲 。\n\
         言 以 甲 之 横 加 甲 之 纵 问 转文 。",
        &mut loader,
    )
    .expect("外传的物应当能跨模块造出来");
    assert_eq!(lines, ["点〔横 三、纵 四〕", "七"]);
}

#[test]
fn records_are_visible_only_when_the_module_hands_them_out() {
    let mut loader = MapLoader::new();
    loader.insert("/形.爻文", "物 点 有 横 、 纵 。\n");
    let message = run_with(
        "取 「/形.爻文」 之 书 为 形 。\n定 甲 为 造 形 之 点 ， 横 三 ， 纵 四 。",
        &mut loader,
    )
    .unwrap_err();
    assert!(message.contains("没有公开物 `点`"), "{message}");

    let message = error("定 甲 为 造 形 之 点 ， 横 三 ， 纵 四 。");
    assert!(message.contains("不是已导入的模块"), "{message}");
}

#[test]
fn records_from_other_modules_keep_their_field_check() {
    let mut loader = MapLoader::new();
    loader.insert("/形.爻文", "外传 物 点 有 横 、 纵 。\n");
    let message = run_with(
        "取 「/形.爻文」 之 书 为 形 。\n定 甲 为 造 形 之 点 ， 纵 四 ， 横 三 。",
        &mut loader,
    )
    .unwrap_err();
    assert!(message.contains("字段"), "{message}");
    assert!(message.contains("形 之 点"), "{message}");
}

#[test]
fn attempt_catches_runtime_failures_as_values() {
    let (lines, _) = run("试 ：\n\
             言 以 一 除以 零 问 转文 。\n\
         倘若 失 以 因 ：\n\
             言 「接住：」 加 以 因 问 错因 。\n\
             倘若 因 ：\n\
                 言 「错误成立」 。\n\
             否则 ：\n\
                 言 「错误不成立」 。\n\
             至此 。\n\
         至此 。\n\
         言 「继续」 。");
    assert_eq!(lines, ["接住：除零", "错误不成立", "继续"]);
}

#[test]
fn attempt_runs_its_body_when_nothing_fails() {
    let (lines, _) = run("试 ：\n\
             言 「甲」 。\n\
         倘若 失 以 因 ：\n\
             言 「乙」 。\n\
         至此 。\n\
         言 「丙」 。");
    assert_eq!(lines, ["甲", "丙"]);
}

#[test]
fn failures_bubble_out_of_called_tasks_until_caught() {
    let (lines, _) = run("立 坏 之 事 ， 如此 办 ：\n\
             答 以 一 除以 零 。\n\
         办 毕 。\n\
         试 ：\n\
             问 坏 。\n\
         倘若 失 以 因 ：\n\
             言 「接住」 加 以 因 问 错因 。\n\
         至此 。");
    assert_eq!(lines, ["接住除零"]);
}

#[test]
fn a_failure_inside_a_catch_clause_reaches_the_outer_attempt() {
    let (lines, _) = run("试 ：\n\
             试 ：\n\
                 言 以 一 除以 零 问 转文 。\n\
             倘若 失 以 内因 ：\n\
                 言 以 一 除以 零 问 转文 。\n\
             至此 。\n\
         倘若 失 以 外因 ：\n\
             言 「外层接住：」 加 以 外因 问 错因 。\n\
         至此 。");
    assert_eq!(lines, ["外层接住：除零"]);
}

#[test]
fn a_failure_outside_any_attempt_still_stops_the_program() {
    let message = error(
        "试 ：\n言 「甲」 。\n倘若 失 以 因 ：\n言 「乙」 。\n至此 。\n\
         言 以 一 除以 零 问 转文 。",
    );
    assert!(message.contains("除零"), "{message}");
}

#[test]
fn shipped_programs_use_no_latin_letters() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for relative in [
        "lang/examples/sum.爻文",
        "lang/examples/words.爻文",
        "lang/examples/原生.爻文",
        "lang/selfhost/compiler.爻文",
    ] {
        let path = root.join(relative);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        for (index, line) in text.lines().enumerate() {
            assert!(
                !line.chars().any(|character| character.is_ascii_alphabetic()),
                "{}:{} 出现了拉丁字母",
                path.display(),
                index + 1
            );
        }
    }
}

#[test]
fn the_machine_layer_needs_a_host_that_owns_the_hardware() {
    let message = error("以 一千 、 四 问 读内存 。");
    assert!(message.contains("物理内存层"), "{message}");
    let message = error("以 一千 、 五 、 八 问 写内存 。");
    assert!(message.contains("物理内存层"), "{message}");
    let message = error("以 一千 、 三 问 读内存 。");
    assert!(message.contains("宽度"), "{message}");
    let message = error("以 负 一 、 四 问 读内存 。");
    assert!(message.contains("地址不能是负数"), "{message}");
    let message = error("以 六十四 、 四 问 读端口 。");
    assert!(message.contains("端口层"), "{message}");
    let message = error("以 七万 、 二 问 读端口 。");
    assert!(message.contains("端口"), "{message}");
    let message = error("问 开中断 。");
    assert!(message.contains("中断层"), "{message}");
    let message = error("问 关中断 。");
    assert!(message.contains("中断层"), "{message}");
    let message = error("以 零 问 装中断表 。");
    assert!(message.contains("中断表"), "{message}");
    let message = error("问 停机 。");
    assert!(message.contains("不能停机"), "{message}");
}

#[test]
fn machine_backend_lowers_value_programs_to_runtime_calls() {
    let program = compile_source("言 「你好」 。", &mut MapLoader::new()).expect("应当编译");
    let image = crate::machine::compile(&program).expect("值程序应当生成机器码");
    assert!(image.needs_runtime(), "值映像应当声明需要运行时");
    assert!(image.runtime_calls() > 0, "应当有运行时调用点");
    assert_eq!(image.constants(), ["你好"]);
    assert!(!image.code().is_empty());
}

#[test]
fn elf_images_follow_the_loader_contract() {
    let program =
        compile_source("定 甲 为 七 。\n答 以 甲 。", &mut MapLoader::new()).expect("应当编译");
    let mut image = crate::machine::compile(&program).expect("应当生成机器码");
    let globals = image.globals();
    let file = crate::elf::encode(&mut image);

    assert_eq!(&file[..7], b"\x7fELF\x02\x01\x01");
    assert_eq!(read_u16(&file, 16), 2, "ET_EXEC");
    assert_eq!(read_u16(&file, 18), 62, "EM_X86_64");
    assert_eq!(read_u32(&file, 20), 1, "ELF version");
    assert_eq!(read_u16(&file, 52), 64, "ELF header size");
    assert_eq!(read_u16(&file, 54), 56, "program header size");
    assert_eq!(read_u16(&file, 56), 2, "two loadable segments");

    let entry = read_u64(&file, 24);
    let offset = read_u64(&file, 32) as usize;
    assert_eq!(entry, crate::elf::BASE + crate::elf::CODE_OFFSET);
    assert_eq!(read_u32(&file, offset), 1, "PT_LOAD");
    assert_eq!(read_u32(&file, offset + 4), 5, "read and execute");
    assert_eq!(read_u64(&file, offset + 8), 0, "code starts at file offset zero");
    assert_eq!(read_u64(&file, offset + 16), crate::elf::BASE);
    let code_size = read_u64(&file, offset + 32);
    assert!(entry < crate::elf::BASE + code_size, "entry inside the segment");

    let data = offset + 56;
    assert_eq!(read_u32(&file, data + 4), 6, "read and write");
    assert_eq!(
        read_u64(&file, data + 16),
        crate::elf::BASE + crate::elf::DATA_OFFSET
    );
    assert_eq!(read_u64(&file, data + 32), 0, "globals have no file bytes");
    assert_eq!(read_u64(&file, data + 40), (globals * 8) as u64);

    // The stub calls the Yaoyan entry task, then halts on interrupts translated
    // into `cli; hlt; jmp`.
    let code = crate::elf::CODE_OFFSET as usize;
    assert_eq!(file[code], 0xe8);
    let relative = i32::from_le_bytes(file[code + 1..code + 5].try_into().unwrap());
    assert_eq!(
        (code as i64 + 5 + relative as i64) as usize,
        code + 9 + image.entry()
    );
    assert_eq!(&file[code + 5..code + 9], &[0xfa, 0xf4, 0xeb, 0xfd]);
    assert_eq!(&file[code + 9..], image.code());
}

#[cfg(target_os = "windows")]
mod native {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::ffi::c_void;

    use crate::machine;
    use crate::numeral::number_text;
    use crate::runtime::Runtime;
    use crate::{CaptureHost, MapLoader, Vm, compile_source};

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    const PAGE_READWRITE: u32 = 0x04;

    unsafe extern "system" {
        fn VirtualAlloc(
            address: *mut c_void,
            size: usize,
            allocation: u32,
            protection: u32,
        ) -> *mut c_void;
        fn VirtualFree(address: *mut c_void, size: usize, free_type: u32) -> i32;
    }

    fn image(source: &str) -> machine::Image {
        let program = compile_source(source, &mut MapLoader::new()).expect("程序应当编译成功");
        machine::compile(&program).expect("程序应当能生成机器码")
    }

    /// Runs the generated bytes on the host CPU, the same way a loader would.
    fn execute(image: &mut machine::Image, globals: &mut [i64]) -> i64 {
        image.bind_globals(globals.as_mut_ptr() as u64);
        let size = (image.code().len() + 0xfff) & !0xfff;
        let pointer = unsafe {
            VirtualAlloc(
                core::ptr::null_mut(),
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        };
        assert!(!pointer.is_null(), "VirtualAlloc 失败");
        unsafe {
            core::ptr::copy_nonoverlapping(
                image.code().as_ptr(),
                pointer as *mut u8,
                image.code().len(),
            );
        }
        let entry: extern "C" fn() -> i64 = unsafe {
            core::mem::transmute((pointer as *mut u8).add(image.entry()))
        };
        let value = entry();
        unsafe {
            VirtualFree(pointer, 0, MEM_RELEASE);
        }
        value
    }

    #[test]
    fn native_code_loops_adds_and_calls_tasks() {
        let mut image = image(
            "定 总 为 零 。\n\
             立 累加 之 事 ， 需 止 ， 如此 办 ：\n\
               定 甲 为 零 。\n\
               定 乙 为 一 。\n\
               但凡 乙 不大于 止 尚 立 ， 便 反复 如此 ：\n\
                 改 甲 为 甲 加 乙 。\n\
                 改 乙 为 乙 加 一 。\n\
               至此 。\n\
               答 以 甲 。\n\
             办 毕 。\n\
             改 总 为 以 十 问 累加 。\n\
             答 以 总 。",
        );
        let mut globals = vec![0_i64; image.globals().max(1)];
        assert_eq!(execute(&mut image, &mut globals), 55);
    }

    #[test]
    fn native_code_computes_arithmetic_and_bitwise_results() {
        let mut image = image(
            "定 甲 为 十二 位与 十 。\n\
             定 乙 为 一百二十 除以 五 乘 二 。\n\
             答 以 甲 加 乙 。",
        );
        let mut globals = vec![0_i64; image.globals().max(1)];
        assert_eq!(execute(&mut image, &mut globals), 56);
    }

    #[test]
    fn native_code_recurses_through_its_own_task() {
        let mut image = image(
            "立 阶 之 事 ， 需 数 ， 如此 办 ：\n\
               倘若 数 不大于 一 ：\n\
                 答 以 一 。\n\
               至此 。\n\
               答 以 数 乘 以 数 减 一 问 阶 。\n\
             办 毕 。\n\
             答 以 以 五 问 阶 。",
        );
        let mut globals = vec![0_i64; image.globals().max(1)];
        assert_eq!(execute(&mut image, &mut globals), 120);
    }

    #[test]
    fn native_code_writes_real_memory() {
        let page = unsafe {
            VirtualAlloc(
                core::ptr::null_mut(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        assert!(!page.is_null(), "VirtualAlloc 失败");
        let address = page as u64;

        let high = number_text((address >> 32) as i64);
        let low = number_text((address & 0xffff_ffff) as i64);
        let mut image = image(&format!(
            "定 基 为 {high} 左移 三十二 。\n\
             改 基 为 基 加 {low} 。\n\
             以 基 、 七 、 八 问 写内存 。\n\
             答 以 以 基 、 八 问 读内存 。",
        ));
        let mut globals = vec![0_i64; image.globals().max(1)];
        assert_eq!(execute(&mut image, &mut globals), 7);
        assert_eq!(unsafe { core::ptr::read_volatile(address as *const u64) }, 7);
        unsafe {
            VirtualFree(page, 0, MEM_RELEASE);
        }
    }

    /// Runs a source through the bytecode VM and collects what `言` printed.
    fn vm_lines(source: &str) -> Vec<String> {
        let program = compile_source(source, &mut MapLoader::new()).expect("程序应当编译成功");
        let mut host = CaptureHost::new();
        host.ticks = 77;
        Vm::new(program).run(&mut host).expect("字节码应当运行成功");
        host.lines
    }

    /// Runs the same source as machine code on the host CPU, with a bound value
    /// runtime, and collects its output.
    fn machine_lines(source: &str) -> (Vec<String>, Option<String>) {
        let program = compile_source(source, &mut MapLoader::new()).expect("程序应当编译成功");
        let mut image = machine::compile(&program).expect("值程序应当生成机器码");
        assert!(image.needs_runtime(), "值映像应当声明需要运行时");
        let mut runtime = Runtime::new();
        runtime.prepare(&program.constants);
        runtime.ticks = 77;
        let table = runtime.abi_ptr();
        image.bind_runtime(table);
        let mut globals = vec![0_i64; image.globals().max(1)];
        execute(&mut image, &mut globals);
        let failure = runtime.failure().map(String::from);
        (runtime.lines, failure)
    }

    fn parity(source: &str) -> Vec<String> {
        let expected = vm_lines(source);
        let (lines, failure) = machine_lines(source);
        assert_eq!(failure, None, "机器码运行不应留下未接住的失败");
        assert_eq!(lines, expected, "机器码与字节码输出必须逐条一致");
        lines
    }

    #[test]
    fn native_value_image_prints_text_and_converts() {
        let lines = parity(
            "言 「你好」 。\n\
             言 「值 」 加 以 四十二 问 转文 。\n\
             言 以 未定 问 转文 。",
        );
        assert_eq!(lines, ["你好", "值 四十二", "未定"]);
    }

    #[test]
    fn native_value_image_builds_and_joins_lists() {
        let lines = parity(
            "定 表 为 问 新建 。\n\
             以 表 、 一 问 添入 。\n\
             以 表 、 「二」 问 添入 。\n\
             以 表 、 零 、 十 问 改存 。\n\
             定 项数 为 以 表 问 长度 。\n\
             言 以 项数 问 转文 加 「 」 加 以 表 、 「-」 问 连串 。",
        );
        assert_eq!(lines, ["二 十-二"]);
    }

    #[test]
    fn native_value_image_reads_record_fields() {
        let lines = parity(
            "物 点 有 横 、 纵 。\n\
             定 甲 为 造 点 ， 横 三 ， 纵 四 。\n\
             言 以 甲 之 横 问 转文 。\n\
             改 甲 之 横 为 五 。\n\
             言 甲 。\n\
             言 以 甲 等于 造 点 ， 横 五 ， 纵 四 问 转文 。",
        );
        assert_eq!(lines, ["三", "点〔横 五、纵 四〕", "一"]);
    }

    #[test]
    fn native_value_image_carries_errors_through_tasks() {
        let lines = parity(
            "立 半 之 事 ， 需 数 ， 如此 办 ：\n\
                 倘若 数 取余 二 等于 零 ：\n\
                     答 以 数 除以 二 。\n\
                 否则 ：\n\
                     答 以 以 「不是偶数」 问 错误 。\n\
                 至此 。\n\
             办 毕 。\n\
             定 乙 为 以 三 问 半 。\n\
             倘若 以 乙 问 是错 ：\n\
                 言 「取不到：」 加 以 乙 问 错因 。\n\
             至此 。\n\
             言 乙 。",
        );
        assert_eq!(lines, ["取不到：不是偶数", "错误〔不是偶数〕"]);
    }

    #[test]
    fn native_value_image_catches_failures_with_an_attempt() {
        let lines = parity(
            "试 ：\n\
                 言 以 一 除以 零 问 转文 。\n\
             倘若 失 以 因 ：\n\
                 言 「接住：」 加 以 因 问 错因 。\n\
             至此 。\n\
             言 「继续」 。",
        );
        assert_eq!(lines, ["接住：除零", "继续"]);
    }

    #[test]
    fn native_value_image_bubbles_failures_out_of_tasks() {
        let lines = parity(
            "立 坏 之 事 ， 如此 办 ：\n\
                 答 以 一 除以 零 。\n\
             办 毕 。\n\
             试 ：\n\
                 问 坏 。\n\
             倘若 失 以 因 ：\n\
                 言 「接住」 加 以 因 问 错因 。\n\
             至此 。",
        );
        assert_eq!(lines, ["接住除零"]);
    }

    #[test]
    fn native_value_image_matches_text_builtins() {
        let lines = parity(
            "定 长 为 以 「你好」 问 长度 。\n\
             言 以 长 问 转文 。\n\
             言 以 以 「甲乙」 、 零 问 字节 问 转文 。\n\
             言 以 「你好世界」 、 三 、 六 问 截段 。\n\
             言 以 六十五 问 取字 。\n\
             言 以 以 「四十二」 问 认数 加 一 问 转文 。\n\
             言 以 以 「九」 问 是数 问 转文 。\n\
             言 以 问 此刻 问 转文 。",
        );
        assert_eq!(
            lines,
            ["六", "二百三十一", "好世", "A", "四十三", "一", "七十七"]
        );
    }

    #[test]
    fn native_value_image_keeps_three_valued_logic() {
        let lines = parity(
            "言 以 未定 且 否 问 转文 。\n\
             言 以 未定 或 是 问 转文 。\n\
             言 以 未定 且 是 问 转文 。\n\
             言 未定 。",
        );
        assert_eq!(lines, ["零", "一", "未定", "未定"]);
    }

    #[test]
    fn native_value_image_compares_text_by_content() {
        let lines = parity(
            "定 甲 为 「同」 。\n\
             定 同 为 甲 等于 「同」 。\n\
             定 异 为 甲 不等于 「异」 。\n\
             言 以 同 问 转文 。\n\
             言 以 异 问 转文 。",
        );
        assert_eq!(lines, ["一", "一"]);
    }

    #[test]
    fn native_value_image_records_uncaught_failures() {
        let (lines, failure) =
            machine_lines("言 「甲」 。\n言 以 一 除以 零 问 转文 。\n言 「乙」 。");
        let message = failure.unwrap_or_default();
        assert!(message.contains("除零"), "{message}");
        assert_eq!(lines.first().map(String::as_str), Some("甲"));
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
