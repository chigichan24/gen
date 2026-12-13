# gen

A mobile operating system that ships almost nothing and generates what the
user needs at the moment they need it.

- Screens are [A2UI](https://github.com/google/A2UI) surfaces.
- Capabilities are [AppFunctions](https://developer.android.com/ai/appfunctions)-shaped Functions.
- When a needed Function does not exist, the call faults and the system
  generates an isolated program, a Cell, to implement it.

Read [docs/concepts.md](docs/concepts.md) for the design and
[docs/roadmap.md](docs/roadmap.md) for the plan.

## Status

Step 1 is done: the kernel boots on QEMU `virt` (AArch64), handles exceptions
and timer interrupts, has a heap, and runs with the MMU on.

```sh
cd kernel && cargo run
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
