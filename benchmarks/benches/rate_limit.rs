use criterion::{
    BatchSize, BenchmarkGroup, Criterion, criterion_group, criterion_main, measurement::Measurement,
};
use diom_benchmarks::{BenchmarkContext, setup_cluster, setup_single_server};
use rand::{
    SeedableRng,
    distr::{Alphanumeric, SampleString},
    rngs::StdRng,
};
use reqwest::StatusCode;
use serde_json::json;

fn bench_rate_limiter<'a, M: Measurement>(
    ctx: BenchmarkContext,
    group: &mut BenchmarkGroup<'a, M>,
) {
    let client = ctx.test_client;

    group.sample_size(60);

    let mut rng = StdRng::seed_from_u64(0);

    group.bench_function("token_bucket_large_capacity_large_refill", |b| {
        b.to_async(&ctx.rt).iter_batched(
            || Alphanumeric.sample_string(&mut rng, 16),
            |key| {
                let client = client.clone();
                async move {
                    client
                        .post("v1.rate-limit.limit")
                        .json(json!({
                            "key": key,
                            "units": 1,
                            "config": {
                                "capacity": 1_000_000,
                                "refill_amount": 50_000,
                                "refill_interval_seconds": 1
                            }
                        }))
                        .await
                        .unwrap()
                        .expect(StatusCode::OK);
                }
            },
            BatchSize::SmallInput,
        )
    });

    group.bench_function("token_bucket_large_capacity_small_refill", |b| {
        b.to_async(&ctx.rt).iter_batched(
            || Alphanumeric.sample_string(&mut rng, 16),
            |key| {
                let client = client.clone();
                async move {
                    client
                        .post("v1.rate-limit.limit")
                        .json(json!({
                            "key": key,
                            "units": 1,
                            "config": {
                                "capacity": 1_000_000,
                                "refill_amount": 1,
                                "refill_interval_seconds": 1
                            }
                        }))
                        .await
                        .unwrap()
                        .expect(StatusCode::OK);
                }
            },
            BatchSize::SmallInput,
        )
    });

    group.bench_function("token_bucket_small_capacity", |b| {
        b.to_async(&ctx.rt).iter_batched(
            || Alphanumeric.sample_string(&mut rng, 16),
            |key| {
                let client = client.clone();
                async move {
                    client
                        .post("v1.rate-limit.limit")
                        .json(json!({
                            "key": key,
                            "units": 1,
                            "config": {
                                "capacity": 5,
                                "refill_amount": 1,
                                "refill_interval_seconds": 1
                            }
                        }))
                        .await
                        .unwrap()
                        .expect(StatusCode::OK);
                }
            },
            BatchSize::SmallInput,
        )
    });
}

fn bench_rate_limiter_single(c: &mut Criterion) {
    let ctx = setup_single_server();
    let mut group = c.benchmark_group("rate_limiter_single_server");
    bench_rate_limiter(ctx, &mut group);
}

fn bench_rate_limiter_cluster(c: &mut Criterion) {
    let ctx = setup_cluster(3);
    let mut group = c.benchmark_group("rate_limiter_cluster");
    bench_rate_limiter(ctx, &mut group);
}

criterion_group!(
    rate_limiter,
    bench_rate_limiter_single,
    bench_rate_limiter_cluster
);
criterion_main!(rate_limiter);
