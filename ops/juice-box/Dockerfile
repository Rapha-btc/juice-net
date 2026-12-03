# Build the portable binary on the target architecture first (see README).
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates python3 libgcc-s1 && rm -rf /var/lib/apt/lists/*
COPY target/release/subnet-node /usr/local/bin/subnet-node
COPY ops/juice-box/entrypoint.py /usr/local/bin/juice-entrypoint
USER 1000:1000
ENTRYPOINT ["python3", "/usr/local/bin/juice-entrypoint"]
