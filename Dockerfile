FROM docker.io/rust:alpine AS builder
RUN apk add musl-dev
WORKDIR /src
COPY . .
ENV SQLX_OFFLINE=true
RUN cargo build --release

FROM docker.io/alpine
COPY --from=builder /src/target/release/recipes /usr/local/bin/recipes
COPY templates /app/templates
COPY static /app/static

RUN chown 2000:2000 /app
USER 2000:2000
WORKDIR /app
EXPOSE 4200

ENTRYPOINT [ "/usr/local/bin/recipes" ]
