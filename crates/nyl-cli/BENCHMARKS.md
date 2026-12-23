# Nyl Rust Benchmarks

Run the benchmarks from the workspace root with `mise run bench`. To run
one suite, specify its Cargo target.

```bash
cargo bench -p nyl-cli --bench template_rendering
cargo bench -p nyl-cli --bench config_loading
```

Criterion writes reports under `target/criterion/`. Save a baseline before
a change, then compare the same workload after the change on the same machine.

```bash
cargo bench -p nyl-cli --bench template_rendering -- --save-baseline before
cargo bench -p nyl-cli --bench template_rendering -- --baseline before
```

## Benchmark Suites

### Template Rendering (`benches/template_rendering.rs`)

Tests template engine performance across various scenarios:

- **template_engine_new**: Template engine creation overhead
- **simple_template_render**: Basic variable substitution (`{{ name }}`)
- **complex_template_render**: Full Kubernetes Deployment manifest with loops
- **template_with_b64encode**: Template with custom filter (base64 encoding)
- **yaml_parse_single_doc**: Single YAML document parsing
- **yaml_parse_multi_doc**: Multi-document YAML parsing (3 docs with `---`)
- **json_to_yaml_serialization**: JSON to YAML conversion
- **template_scaling**: Scaling test with 10, 50, and 100 variables

### Configuration Loading (`benches/config_loading.rs`)

Tests configuration discovery and loading performance:

- **config_discovery**: Finding config file via upward directory traversal
- **config_parsing_simple**: TOML project configuration parsing
- **config_load_full**: Full config load including directory creation
