FROM rust:1.100.0-bookworm@sha256:ade39a710ef85f3506cffcfec3e8a24ba090badef1dff2fb798f71d878833fea AS chef
RUN cargo install cargo-chef --version 0.1.78 --locked
WORKDIR /src

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path /recipe.json

FROM chef AS build
COPY --from=planner /recipe.json /recipe.json
COPY third-party/nkeys-compat/ third-party/nkeys-compat/
RUN cargo chef cook --locked --release -p master-data --recipe-path /recipe.json
COPY . .
RUN cargo build --locked --release -p master-data

FROM debian:bookworm-20261104-slim@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc
# Remove these pins when a reviewed base includes the fixes.
RUN apt-get update \
    && apt-get install -y --no-install-recommends --only-upgrade \
        bsdutils=1:2.38.1-5+deb12u4 libblkid1=2.38.1-5+deb12u4 \
        libc-bin=2.36-9+deb12u15 libc6=2.36-9+deb12u15 \
        libmount1=2.38.1-5+deb12u4 libuuid1=2.38.1-5+deb12u4 \
        util-linux=2.38.1-5+deb12u4 \
        libpam-modules=1.5.2-6+deb12u3 libpam-modules-bin=1.5.2-6+deb12u3 \
        libpam-runtime=1.5.2-6+deb12u3 libpam0g=1.5.2-6+deb12u3 \
        libzstd1=1.5.4+dfsg2-5+deb12u1 \
        zlib1g=1:1.2.13.dfsg-1+deb12u1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/master-data /usr/local/bin/master-data
# The synthetic seed; `erpctl demo-data` copies it out and runs it against the owner APIs.
COPY tools/seed/seed_master_data.py tools/seed/master_data_words.json /opt/erp4us/seed/
# GET /v1/version reports the build; publish passes both (erp4us-platform#307).
ARG ERP4US_BUILD_COMMIT=
ARG ERP4US_BUILD_DATE=
ENV ERP4US_BUILD_COMMIT=$ERP4US_BUILD_COMMIT ERP4US_BUILD_DATE=$ERP4US_BUILD_DATE
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/master-data"]
