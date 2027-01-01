#!/bin/sh
# Downloads Cohere Transcribe 2 Nano, the English speech model, made smaller, into
# models/cohere. It is too big for Git. Files that are there already are kept.
set -eu
cd "$(dirname "$0")/.."
from=https://huggingface.co/onnx-community/cohere-transcribe-2.0-nano-ONNX/resolve/772ddbc4c50b683b944afd58dc48e1bbc9040797
to=models/cohere
mkdir -p "$to"
while read -r sum file; do
    name=${file##*/}
    is_right() { [ "$(shasum -a 256 "$1" 2>/dev/null | cut -d' ' -f1)" = "$sum" ]; }
    is_right "$to/$name" && continue
    echo "downloading $file"
    curl -fL --retry 3 --progress-bar -o "$to/$name.part" "$from/$file"
    if ! is_right "$to/$name.part"; then
        rm "$to/$name.part"
        echo "$file isn't the file that Rino was made for" >&2
        exit 1
    fi
    mv "$to/$name.part" "$to/$name"
done <<'EOF'
2ba39f89770b172014a910b8e4f13fc628ed9f054121652abb12ef208b48c798 onnx/encoder_model_q4f16.onnx
1b842e5a9edefae5767f213df14843905eb82339597979017364449dfe1120a9 onnx/encoder_model_q4f16.onnx_data
4cfefda868de8c21a6dc61f1b02866fa9a6a2a6adc665f3fa2ed7d7d4aae2a87 onnx/decoder_model_merged_q4.onnx
f16753ba8f7be5743b85430768d2f956aee6cf88bd16ca858e2234488a385a67 onnx/decoder_model_merged_q4.onnx_data
e1d0e811976d86979b8d4320d26b52c626b45588b1d9bb39846613bdb054fee5 tokenizer.json
EOF
