# Framework Route & Dependency-Injection Extraction — Engineering Design

**Primary crates:** language plugins, `rgctl-extraction`, `rgctl-analysis`  
**Relations:** `ExposesRoute`, `Injects`, `AnnotatedWith`

## 1. System Overview & Data Flow

Framework extraction turns language-specific route and DI patterns into typed graph relations. It does not execute the framework; it records static declarations and their evidence.

```text
Language plugin
  -> route/DI/annotation facts
  -> ExposesRoute / Injects / AnnotatedWith relations
  -> graph builder
  -> entry-point, dead-code, blast-radius, threat-model consumers
```

## 2. Algorithm

### Route extraction

Language plugins inspect supported annotations, decorators, attributes, and route declarations. The graph records an `ExposesRoute` edge from the handler function to a route node with method/path properties where available. Route nodes are deduplicated by qualified name during multi-repo merge.

### Dependency injection

Plugins record `Injects` from the injected class/function to the target type or provider. `call_context` records the observed mechanism (for example `@Inject`, `@PersistenceContext`, constructor parameter, or framework state parameter).

### Boundary classification

`boundary.rs` provides data-driven catalogs that map annotations, name substrings, path substrings, and HTTP method tokens to:

- `REST_ENDPOINT`
- `MESSAGING_CONSUMER`
- `SCHEDULED_JOB`
- `CLI_ENTRYPOINT`
- `TEST`
- `INTERNAL`

These labels are used by blast-radius classification and threat-model entry-point selection.

## 3. Consumers

| Consumer | Use |
|---|---|
| Blast radius | entry-point / external boundary labels |
| Dead code | roots from `ExposesRoute` and framework annotations |
| Threat model | HTTP/messaging entry points, surfaces, trust boundaries |
| Review | route/call-path changes |
| Migration | package/API surface context |

## 4. CLI Contract & Implementation Map

```bash
rgctl -f json relations -e exposesroute
rgctl -f json relations -e injects
rgctl -f json blast-radius <symbol> --classify-boundary
rgctl vuln threat-model
```

| Component | Source |
|---|---|
| Relation schema | `crates/rgctl-graph/src/schema.rs` |
| Relation materialization | `crates/rgctl-extraction/src/graph_builder.rs` |
| Boundary catalogs | `crates/rgctl-analysis/src/boundary.rs` |
| Framework annotation roots | `crates/rgctl-analysis/src/dead_code.rs` |
| Language rules | `crates/rgctl-lang-*/src/plugin.rs` |

## 5. Limits & Boundaries

- Coverage is per framework and per language; unsupported frameworks fall back to generic structure.
- Dynamic route registration, reflection-based DI, middleware, and gateway-level configuration may not appear.
- A route edge is static evidence, not proof that the route is deployed or reachable.
- `Injects` records a declared dependency, not guaranteed runtime wiring.

## 6. Validation

Plugin tests assert route and DI extraction for Java, Python, Rust, and TypeScript fixtures. Dead-code tests cover anchored framework annotations and root propagation. Threat-model fixtures verify entry-point classification and unsupported-feature gaps.

## Related

- [Dependency injection and frameworks guide](https://rgctl.io/docs/guides/dependency-injection-and-frameworks/)
- [Threat-model generation](threat-model-generation.md)
- [Dead-code design](dead-code-design.md)
