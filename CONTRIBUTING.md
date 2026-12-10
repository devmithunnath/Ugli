# Contributing

Open a focused pull request against main. Describe the behavior change and the commands you used to verify it. Use generated media for tests so recordings and transcripts stay private.

Run `python3 scripts/verify-assets.py` after changing creative assets. Include each new asset's upstream source, license text and SHA-256 in the corresponding manifest. Use the pinned Rust toolchain for engine changes.
