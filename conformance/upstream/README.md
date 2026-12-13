# Upstream conformance data

Files here are copied unchanged from other projects, so the conformance
harness runs the same checks offline and at a fixed version. Refresh them by
copying the same paths from a newer commit and updating the commits below.

| Directory | Source | Commit | License |
| --- | --- | --- | --- |
| `a2ui/` | [google/A2UI](https://github.com/google/A2UI) `conformance/core/`: `message_processor_v1_0.yaml`, `validator_v1_0.yaml`, `error_responses.yaml`, `composition_constraints.yaml`, `reserved_keys.yaml`, `data_model_pointers.yaml`, `data_deletion.yaml`, `validation_result.yaml`; `conformance/test_data/catalogs/allowed_callers_catalog_v1_0.json` as `a2ui/catalogs/` | `0ceb6de7831fef6e3028c7f6531ba9e9a7d0637e` | Apache 2.0, `a2ui/LICENSE` |
| `androidx-appfunctions/` | [androidx/androidx](https://github.com/androidx/androidx) `appfunctions/appfunctions-compiler/src/test/test-data/output/xml/`, without the legacy (`*_app_function.xml`, `*_legacy.xml`) files | `e644fd530e4dac02ea41359ffc29d00ff118ba14` | Apache 2.0, `androidx-appfunctions/LICENSE` |
| `kernel/spec/a2ui/` (outside this directory, because the kernel embeds it) | [google/A2UI](https://github.com/google/A2UI) `catalogs/basic/v1/catalog.json` as `basic_catalog_v1.json`, `specification/v1_0/json/common_types.json` as `common_types_v1.json` | `0ceb6de7831fef6e3028c7f6531ba9e9a7d0637e` | Apache 2.0, `kernel/spec/a2ui/LICENSE` |
