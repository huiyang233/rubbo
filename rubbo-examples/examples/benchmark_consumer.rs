use rubbo::{ConsumerBuilder, Registry, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::time::Instant;

#[rubbo::reference(interface_name = "com.example.BenchmarkService", version = "1.0.0", group = "benchmark", timeout = 3000)]
trait BenchmarkService: Send + Sync {
    async fn hello(&self, msg: String) -> String;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Basic setup
    let concurrency = std::env::var("BENCH_CONCURRENCY").unwrap_or("50".to_string()).parse::<usize>().unwrap();
    let total_requests = std::env::var("BENCH_REQUESTS").unwrap_or("10000".to_string()).parse::<usize>().unwrap();
    
    println!("Starting benchmark consumer...");
    println!("Concurrency: {}", concurrency);
    println!("Total Requests: {}", total_requests);

    let consumer = ConsumerBuilder::new()
        .application("benchmark-consumer")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .serialization(Serialize::Fastjson2)
        .reference::<dyn BenchmarkService>()
        .build()
        .await?;

    println!("Consumer started, waiting for service discovery...");
    // Warmup / wait for address
    let service = consumer.reference::<dyn BenchmarkService>().await?;
    
    // Simple warmup
    for _ in 0..10 {
        let _ = service.hello("warmup".to_string()).await;
    }
    println!("Warmup done. Starting test...");

    let start_time = Instant::now();
    let counter = Arc::new(AtomicUsize::new(0));
    let success_counter = Arc::new(AtomicUsize::new(0));
    let error_counter = Arc::new(AtomicUsize::new(0));
    let total_latency_us = Arc::new(AtomicUsize::new(0)); // Total latency in microseconds

    let mut handles = Vec::new();
    let requests_per_thread = total_requests / concurrency;

    for _ in 0..concurrency {
        let service_clone = service.clone();
        let counter_clone = counter.clone();
        let success_clone = success_counter.clone();
        let error_clone = error_counter.clone();
        let latency_clone = total_latency_us.clone();

        handles.push(tokio::spawn(async move {
            for _ in 0..requests_per_thread {
                let req_start = Instant::now();
                match service_clone.hello("bench".to_string()).await {
                    Ok(_) => {
                        success_clone.fetch_add(1, Ordering::Relaxed);
                        let duration = req_start.elapsed().as_micros() as usize;
                        latency_clone.fetch_add(duration, Ordering::Relaxed);
                    }
                    Err(_e) => {
                        // eprintln!("Error: {:?}", e); // Minimize printing
                        error_clone.fetch_add(1, Ordering::Relaxed);
                    }
                }
                counter_clone.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }

    for handle in handles {
        handle.await?;
    }

    let duration = start_time.elapsed();
    let total_ops = counter.load(Ordering::Relaxed);
    let success_ops = success_counter.load(Ordering::Relaxed);
    let error_ops = error_counter.load(Ordering::Relaxed);
    let total_lat = total_latency_us.load(Ordering::Relaxed);

    let qps = total_ops as f64 / duration.as_secs_f64();
    let avg_latency_us = if success_ops > 0 {
        total_lat as f64 / success_ops as f64
    } else {
        0.0
    };

    println!("Benchmark finished in {:.2?}", duration);
    println!("Total Requests: {}", total_ops);
    println!("Successful: {}", success_ops);
    println!("Errors: {}", error_ops);
    println!("QPS: {:.2}", qps);
    println!("Avg Latency: {:.2} us", avg_latency_us);

    Ok(())
}
