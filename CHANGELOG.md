# Changelog

## 0.1.0

First version.

- `list`: configured hooks with matcher, command, timeout and the file and line they come from
- `lint`: 28 static checks, as text, JSON or GitHub annotations
- `fire`: sends one simulated event to the matching hooks and explains the result
- `test`: cases from `hookproof.toml`, as text, JSON or JUnit XML
- `bench`: how long the matching hooks take
- `events`: what each event compares its matcher with, and what exit 2 does
