FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /src/target/release/justtherecipe /justtherecipe
EXPOSE 8080
HEALTHCHECK --interval=1m --timeout=5s CMD ["/justtherecipe", "healthcheck"]
ENTRYPOINT ["/justtherecipe"]
