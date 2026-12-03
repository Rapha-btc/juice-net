# Build the portable binary on the target architecture first (see README).
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates python3 libgcc-s1 && rm -rf /var/lib/apt/lists/*
COPY target/release/subnet-node /usr/local/bin/subnet-node
COPY ops/juice-box/entrypoint.py /usr/local/bin/juice-entrypoint
COPY ops/juice-box/observer-proxy.py /usr/local/bin/juice-observer-proxy
COPY ops/juice-box/rpc-gateway.py /usr/local/bin/juice-rpc-gateway
USER 1000:1000
ENTRYPOINT ["python3", "/usr/local/bin/juice-entrypoint"]
