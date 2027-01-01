"""Keep the two implementations of ordinary session learning in step."""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
RUST = ROOT / "windows/src/identity_proof.rs"
SWIFT = ROOT / "mac/Sources/GlideCore/IdentityProof.swift"


def check_switches(rust, swift):
    def value(source, declaration, end, path):
        values = re.findall(r"^" + declaration + r"[ \t]*=[ \t]*(true|false)" + end + r"[ \t]*$",
                            source, re.MULTILINE)
        if len(values) != 1:
            raise ValueError(f"Expected one identity learning switch in {path}")
        return values[0]

    rust_value = value(rust, r"pub\(crate\) const ENABLED: bool", ";", RUST)
    apple = value(swift, "private let learnSessionIdentities", "", SWIFT)
    if rust_value != apple:
        raise ValueError(f"Identity learning differs between Rust ({rust_value}) and Swift ({apple})")


class IdentitySwitchTests(unittest.TestCase):
    def test_sources(self):
        check_switches(RUST.read_text(encoding="utf-8"), SWIFT.read_text(encoding="utf-8"))

    def test_both_states_and_mismatch(self):
        for state, other in [("true", "false"), ("false", "true")]:
            rust = f"pub(crate) const ENABLED: bool = {state};"
            swift = f"private let learnSessionIdentities = {state}"
            check_switches(rust, swift)
            with self.assertRaisesRegex(ValueError, "differs"):
                check_switches(rust, swift.replace(state, other))
            for left, right in [("", swift), (rust, "// " + swift), (rust + "\n" + rust, swift)]:
                with self.assertRaisesRegex(ValueError, "Expected one"):
                    check_switches(left, right)


if __name__ == "__main__":
    unittest.main()
