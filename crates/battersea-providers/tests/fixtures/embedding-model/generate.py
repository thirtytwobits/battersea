"""Writes the Model2Vec fixture model beside this script.

The model has a WordPiece vocabulary of a few words and four-component vectors computed from
each token's position, so the files are the same on every run.
"""

import json
import math
import struct
from pathlib import Path

WORDS = ["cat", "mat", "dog", "sat", "on", "the", "a", "is", "where", "sleeps"]
SPECIAL = ["[PAD]", "[UNK]"]
DIMENSION = 4


def tokenizer() -> dict:
    vocabulary = {token: index for index, token in enumerate(SPECIAL + WORDS)}
    added = [
        {
            "id": vocabulary[token],
            "content": token,
            "single_word": False,
            "lstrip": False,
            "rstrip": False,
            "normalized": False,
            "special": True,
        }
        for token in SPECIAL
    ]
    return {
        "version": "1.0",
        "truncation": None,
        "padding": None,
        "added_tokens": added,
        "normalizer": {
            "type": "BertNormalizer",
            "clean_text": True,
            "handle_chinese_chars": True,
            "strip_accents": None,
            "lowercase": True,
        },
        "pre_tokenizer": {"type": "BertPreTokenizer"},
        "post_processor": None,
        "decoder": {"type": "WordPiece", "prefix": "##", "cleanup": True},
        "model": {
            "type": "WordPiece",
            "unk_token": "[UNK]",
            "continuing_subword_prefix": "##",
            "max_input_chars_per_word": 100,
            "vocab": vocabulary,
        },
    }


def vector(index: int) -> list[float]:
    """The vector of the token at `index`: zero for a special token."""
    if index < len(SPECIAL):
        return [0.0] * DIMENSION
    return [math.sin(index * (component + 1)) for component in range(DIMENSION)]


def safetensors() -> bytes:
    rows = len(SPECIAL) + len(WORDS)
    data = b"".join(struct.pack("<4f", *vector(index)) for index in range(rows))
    header = json.dumps(
        {
            "embeddings": {
                "dtype": "F32",
                "shape": [rows, DIMENSION],
                "data_offsets": [0, len(data)],
            }
        },
        separators=(",", ":"),
    ).encode()
    header += b" " * (-len(header) % 8)
    return struct.pack("<Q", len(header)) + header + data


def main() -> None:
    directory = Path(__file__).parent
    config = {"model_type": "model2vec", "hidden_dim": DIMENSION, "normalize": True}
    (directory / "config.json").write_text(json.dumps(config, indent=2) + "\n")
    (directory / "tokenizer.json").write_text(json.dumps(tokenizer(), indent=2) + "\n")
    (directory / "model.safetensors").write_bytes(safetensors())


if __name__ == "__main__":
    main()
