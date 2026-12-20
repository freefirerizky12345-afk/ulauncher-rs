"""Dump the Python calc mode's behaviour for a corpus of queries.

Run from the repository root with the Python source importable:

    PYTHONPATH=. python3 rust/tests/fixtures/generate_calc_oracle.py

The Rust port cross-checks against the resulting JSON in
`rust/tests/calc_parity.rs`, so any drift from the Python implementation shows
up as a test failure instead of a silent behaviour change.
"""

import json
import os

from ulauncher.internals.query import Query
from ulauncher.modes.calc.calc_mode import (
    CalcMode,
    _eval_normalized,  # noqa: PLC2701
    _is_enabled,  # noqa: PLC2701
    eval_expr,
    get_completions,
    normalize_expr,
)

QUERIES = [
    # Plain numbers and bases.
    "5", "-5", "0", "-0.0", "0.0", ".5", "5.", "5.e3", "1e16", "1e-7", "1e-400",
    "1e1000", "1.5e-3", "1.5E+3", "5e-1", "1_000", "1_0.5", "0x10", "0o17", "0b101",
    "0b11+0x1", "123456789012345678901234567890", "1.234567890123456789",
    # Operators and precedence.
    "3+2", "3+2*", "2-2", "5%2", "2**6", "2^6", "2**-1", "2**0.5", "10**-2",
    "(-2)**2", "-2**2", "2**3**2", "5//2", "5<<2", "5@2", "1+~5", "~5", "5&3",
    "5|3", "5^3", "--5", "+2", "+pi", "-2*3/2**2%3",
    # Normalisation of incomplete input.
    "5+", "5-", "5--", "5*-", "*5", "5**", "7 **", "(7", "(5/0", "5*sqrt(", "sin(",
    "5*sin(", "5*foo(", "7-zip(", "5*mysin(", "sqrt()", "()", "(", ")", "(5))", "5)",
    "1.", "1e", "1e+", "1.2.3", "5..2", "sqrt(*2)",
    # Constants and calls.
    "pi", "-pi", "e", "-e", "pi * 2", "pi*2", "e**2", "exp(2)", "sqrt(2)",
    "sqrt(2,3)", "sqrt(x=1)", "(sqrt)(2)", "sin(pi)", "1+sin(pi/2)", "exp(ln(100))",
    "exp(ln(1000000))", "gamma(6)", "lgamma(3)", "ln(gamma(3))", "pi * 2 + exp(4)",
    "log10(e) / cos(5)", "cos(tanh(tan(2", "atan(sin(erf(8", "cosh(erfc(1.2))",
    "asin(acosh(1.2))", "sinh(acos(0.4", "asinh(6) + atanh(0.9) + ln(0.7)",
    "cos(tanh(tan(2)))", "atanh(0.5)", "erf(1)", "erfc(26.5)", "erfc(27)",
    "lgamma(1e-300)", "gamma(171.5)", "gamma(-1.5)", "gamma(0.1)",
    # Decimal behaviour that must not regress.
    "110 / 3", "1.1 + 2.2", "0.1+0.2", "3.300 + 7.1", "5.5 + 3.50", "10 / 3.0",
    "1/3", "12 / 1,5", "10^30", "2^50", "2^3322", "10^1000", "123456789012345.6789",
    "10000000000000.5", "1e308*10", "0.5e3+ (11**3+-2^3)",
    "1 + 2*3**(4^5) / (6 + -7)", "sqrt(2)**2", "sqrt(2)**2.5", "5.5 * 10",
    # Errors.
    "1/0", "(5/0", "0.5/0", "1%0", "0**0", "0**-1", "sqrt(-1)", "ln(0)", "log10(0)",
    "acos(2)", "asin(2)", "atanh(1)", "acosh(0.5)", "gamma(-1)", "gamma(0)",
    "sinh(1e300)", "2**100000", "2**1000000", "3++", "6 2", "()*2", "a+b",
    "sqrt()+1", "2pi", "1j", "1+1j", "True+1", "'a'+'b'", "1<2", "1+(2 and 3)",
    "1 if 2 else 3",
    # Partial names and completions.
    "5*s", "5*sq", "5*sqrt", "5 * si", "2*sqrt(3)+co", "sqrt(s", "(co", "-s",
    "5*st", "5*ah", "0ad", "2fa", "10a", "2-player", "wifi-s", "5*zz", "5*sqx", "sq",
    "co", "5*as", "5*qt", "5*p", "5*pi", "5*e", "5 * sq", "sqrt(2)+ta",
    "Add/Remove", "relative/path/to/file.ext", "asdf()", "exp", "cos", "tan", "pie",
    "pi2", "cospitanagamma", "pi e",
]

HANDLED = [
    "3+2", "3+2*", "2-2", "5%2", "5*s", "5*e", "5*sqrt(", "5*sqrt(2", "5*sq", "3++",
    "6 2", "()*2", "a+b", "sqrt()+1", "2pi", "1/0", "1%0", "2**100000", "sqrt(-1)",
    "ln(0)", "acos(2)", "gamma(-1)", "5*pi", "0x10", "pi", "-pi",
]

ACTIVATIONS = ["copy", "complete", "unknown"]


def raw_results(mode: CalcMode, query_str: str) -> list[object]:
    """The `Result` objects the mode renders for a query."""
    results: list[object] = []

    def collect(message: object) -> None:
        if isinstance(message, dict) and message.get("type") == "effect:render_results":
            results.extend(message["results"])

    mode.handle_query(Query(None, query_str), collect)
    return results


def collect_results(mode: CalcMode, query_str: str) -> list[dict]:
    results: list[dict] = []
    for result in raw_results(mode, query_str):
        # Icons are absolute paths that depend on the install location.
        results.append({key: value for key, value in result.items() if key != "icon"})
    return results


def activation_effects(mode: CalcMode) -> dict[str, dict]:
    """Record the effect and emitted event of each activation."""
    from ulauncher.modes.calc import calc_mode as module

    recorded: dict[str, dict] = {}
    emitted: list[tuple[str, tuple]] = []
    original_emit = module._events.emit  # noqa: SLF001

    def capture(event_name: str, *args: object) -> None:
        emitted.append((event_name, args))

    module._events.emit = capture  # type: ignore[method-assign]
    try:
        for query in HANDLED:
            results = raw_results(mode, query)
            for action in ACTIVATIONS:
                key = f"{query}|{action}"
                effects: list[dict] = []
                emitted.clear()
                try:
                    mode.activate_result(
                        action, results[0], Query(None, query), effects.append
                    )
                except Exception as error:  # noqa: BLE001
                    recorded[key] = {"error": type(error).__name__}
                    continue
                recorded[key] = {
                    "effect": effects[0] if len(effects) == 1 else effects,
                    "emitted": [
                        [name, [str(arg) for arg in args]] for name, args in emitted
                    ],
                }
    finally:
        module._events.emit = original_emit  # type: ignore[method-assign]
    return recorded


def main() -> None:
    mode = CalcMode()
    entries = []
    for query in QUERIES:
        entry = {
            "query": query,
            "normalized": normalize_expr(query),
            "enabled": _is_enabled(normalize_expr(query)),
            "matches": mode.matches_query_str(query),
            "completions": [list(pair) for pair in get_completions(query)],
        }
        try:
            entry["eval"] = eval_expr(query)
        except Exception as error:  # noqa: BLE001 - record the exception type
            entry["eval_error"] = type(error).__name__
        entries.append(entry)

    handled = {query: collect_results(mode, query) for query in HANDLED}
    activations = activation_effects(mode)

    payload = {
        "entries": entries,
        "handled": handled,
        "activations": activations,
        "functions": _function_names(),
        "descriptions": {
            name: description for name, description in _descriptions().items()
        },
    }
    target = os.path.join(os.path.dirname(__file__), "calc_oracle.json")
    with open(target, "w", encoding="utf-8") as handle:
        json.dump(payload, handle, indent=1, sort_keys=True)
        handle.write("\n")
    print(f"wrote {target}: {len(entries)} entries")


def _function_names() -> list[str]:
    from ulauncher.modes.calc.calc_mode import constants, functions

    return [*functions, *constants]


def _descriptions() -> dict[str, str]:
    from ulauncher.modes.calc.calc_mode import descriptions

    return descriptions


if __name__ == "__main__":
    main()
