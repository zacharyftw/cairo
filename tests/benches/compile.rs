use std::path::PathBuf;

use cairo_lang_compiler::db::RootDatabase;
use cairo_lang_compiler::project::setup_project;
use cairo_lang_compiler::{CompilerConfig, compile_cairo_project_at_path, compile_prepared_db};
use cairo_lang_defs::db::DefsGroup;
use cairo_lang_filesystem::ids::CrateInput;
use cairo_lang_lowering::db::LoweringGroup;
use cairo_lang_lowering::optimizations::config::Optimizations;
use cairo_lang_lowering::utils::InliningStrategy;
use cairo_lang_parser::db::ParserGroup;
use cairo_lang_semantic::db::SemanticGroup;
use cairo_lang_sierra_generator::db::SierraGenGroup;
use cairo_lang_sierra_to_casm::compiler::{SierraToCasmConfig, compile as sierra_to_casm_compile};
use cairo_lang_sierra_to_casm::metadata::calc_metadata;
use cairo_lang_sierra_type_size::ProgramRegistryInfo;
use criterion::{Criterion, criterion_group, criterion_main};

fn examples_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("examples")
}

// ============================================================================
// End-to-end compilation benchmarks across different program patterns
// ============================================================================

fn bench_compile_programs(c: &mut Criterion) {
    let examples = examples_path();

    let mut group = c.benchmark_group("compile");
    group.sample_size(10);

    // Minimal recursive function — baseline.
    group.bench_function("fib", |b| {
        let path = examples.join("fib.cairo");
        b.iter(|| {
            compile_cairo_project_at_path(
                &path,
                CompilerConfig::default(),
                InliningStrategy::Default,
            )
            .unwrap()
        });
    });

    // Loop-based iteration — tests loop lowering.
    group.bench_function("fib_loop", |b| {
        let path = examples.join("fib_loop.cairo");
        b.iter(|| {
            compile_cairo_project_at_path(
                &path,
                CompilerConfig::default(),
                InliningStrategy::Default,
            )
            .unwrap()
        });
    });

    // Array manipulation — tests reference semantics, snapshots.
    group.bench_function("fib_array", |b| {
        let path = examples.join("fib_array.cairo");
        b.iter(|| {
            compile_cairo_project_at_path(
                &path,
                CompilerConfig::default(),
                InliningStrategy::Default,
            )
            .unwrap()
        });
    });

    // Enum matching and generics — tests enum lowering, match optimization.
    group.bench_function("enum_flow", |b| {
        let path = examples.join("enum_flow.cairo");
        b.iter(|| {
            compile_cairo_project_at_path(
                &path,
                CompilerConfig::default(),
                InliningStrategy::Default,
            )
            .unwrap()
        });
    });

    // Pedersen hash — tests builtins and extern function handling.
    group.bench_function("hash_chain", |b| {
        let path = examples.join("hash_chain.cairo");
        b.iter(|| {
            compile_cairo_project_at_path(
                &path,
                CompilerConfig::default(),
                InliningStrategy::Default,
            )
            .unwrap()
        });
    });

    // All examples together via the project — tests multi-module compilation.
    group.bench_function("all_examples", |b| {
        let path = examples.join("cairo_project.toml");
        b.iter(|| {
            compile_cairo_project_at_path(
                &path,
                CompilerConfig::default(),
                InliningStrategy::Default,
            )
            .unwrap()
        });
    });

    group.finish();
}

// ============================================================================
// Per-stage benchmarks: isolates parsing, semantic analysis, lowering, and
// Sierra generation by pre-building the Salsa db and measuring each stage
// independently.
// ============================================================================

fn bench_compiler_stages(c: &mut Criterion) {
    let examples = examples_path();

    // Build a fully-initialized database once for stage benchmarks.
    let mut db = RootDatabase::builder()
        .with_optimizations(Optimizations::enabled_with_default_movable_functions(
            InliningStrategy::Default,
        ))
        .detect_corelib()
        .build()
        .unwrap();
    let main_crate_inputs = setup_project(&mut db, &examples.join("cairo_project.toml")).unwrap();
    let main_crate_ids = CrateInput::into_crate_ids(&db, main_crate_inputs);

    // Collect all modules and files up front.
    let all_modules: Vec<_> =
        main_crate_ids.iter().flat_map(|crate_id| db.crate_modules(*crate_id).to_vec()).collect();
    let all_files: Vec<_> = all_modules
        .iter()
        .flat_map(|module_id| db.module_files(*module_id).unwrap_or_default().to_vec())
        .collect();

    // --- Parsing ---
    {
        let mut group = c.benchmark_group("stage/parse");
        group.sample_size(10);

        group.bench_function("all_examples", |b| {
            b.iter(|| {
                for &file_id in &all_files {
                    let _ = db.file_syntax(file_id);
                }
            });
        });

        group.finish();
    }

    // --- Semantic analysis ---
    {
        let mut group = c.benchmark_group("stage/semantic");
        group.sample_size(10);

        group.bench_function("all_examples", |b| {
            b.iter(|| {
                for &module_id in &all_modules {
                    let _ = db.module_semantic_diagnostics(module_id);
                }
            });
        });

        group.finish();
    }

    // --- Lowering ---
    {
        let mut group = c.benchmark_group("stage/lowering");
        group.sample_size(10);

        group.bench_function("all_examples", |b| {
            b.iter(|| {
                for &module_id in &all_modules {
                    let _ = db.module_lowering_diagnostics(module_id);
                }
            });
        });

        group.finish();
    }

    // --- Sierra generation ---
    {
        let mut group = c.benchmark_group("stage/sierra_gen");
        group.sample_size(10);

        let crate_ids = main_crate_ids.clone();
        group.bench_function("all_examples", |b| {
            b.iter(|| {
                db.get_sierra_program(crate_ids.clone()).unwrap();
            });
        });

        group.finish();
    }
}

// ============================================================================
// Sierra-to-CASM benchmark: measures the backend compilation from Sierra IR
// to executable CASM bytecode.
// ============================================================================

fn bench_sierra_to_casm(c: &mut Criterion) {
    let examples = examples_path();

    // Compile to Sierra first.
    let mut db = RootDatabase::builder()
        .with_optimizations(Optimizations::enabled_with_default_movable_functions(
            InliningStrategy::Default,
        ))
        .detect_corelib()
        .build()
        .unwrap();
    let main_crate_inputs = setup_project(&mut db, &examples.join("cairo_project.toml")).unwrap();
    let main_crate_ids = CrateInput::into_crate_ids(&db, main_crate_inputs);

    let sierra_program_with_debug =
        compile_prepared_db(&db, main_crate_ids, CompilerConfig::default()).unwrap();
    let sierra_program = sierra_program_with_debug.program;

    let program_info = ProgramRegistryInfo::new(&sierra_program).unwrap();
    let metadata = calc_metadata(&sierra_program, &program_info, Default::default()).unwrap();

    let mut group = c.benchmark_group("sierra_to_casm");
    group.sample_size(10);

    group.bench_function("all_examples", |b| {
        b.iter(|| {
            sierra_to_casm_compile(
                &sierra_program,
                &program_info,
                &metadata,
                SierraToCasmConfig { gas_usage_check: true, max_bytecode_size: usize::MAX },
            )
            .unwrap()
        });
    });

    group.finish();
}

// ============================================================================
// Inlining strategy comparison: measures the impact of inlining on
// compilation time.
// ============================================================================

fn bench_inlining_strategies(c: &mut Criterion) {
    let examples = examples_path();

    let mut group = c.benchmark_group("inlining");
    group.sample_size(10);

    group.bench_function("default", |b| {
        let path = examples.join("cairo_project.toml");
        b.iter(|| {
            compile_cairo_project_at_path(
                &path,
                CompilerConfig::default(),
                InliningStrategy::Default,
            )
            .unwrap()
        });
    });

    group.bench_function("avoid", |b| {
        let path = examples.join("cairo_project.toml");
        b.iter(|| {
            compile_cairo_project_at_path(&path, CompilerConfig::default(), InliningStrategy::Avoid)
                .unwrap()
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_compile_programs,
    bench_compiler_stages,
    bench_sierra_to_casm,
    bench_inlining_strategies,
);
criterion_main!(benches);
