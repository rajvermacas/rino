#!/bin/sh
# Downloads Moonshine Medium, the English speech model, from its makers into
# models/moonshine. It is too big for Git. Files that are there already are kept.
set -eu
cd "$(dirname "$0")/.."
from=https://download.moonshine.ai/model/medium-streaming-en/quantized_26_08_21
to=models/moonshine
mkdir -p "$to"
while read -r sum file; do
    is_right() { [ "$(shasum -a 256 "$1" 2>/dev/null | cut -d' ' -f1)" = "$sum" ]; }
    is_right "$to/$file" && continue
    echo "downloading $file"
    curl -fL --retry 3 --progress-bar -o "$to/$file.part" "$from/$file"
    if ! is_right "$to/$file.part"; then
        rm "$to/$file.part"
        echo "$file isn't the file that Rino was made for" >&2
        exit 1
    fi
    mv "$to/$file.part" "$to/$file"
done <<'EOF'
95768855c70c8251eeecc05fedf69999da1b8ab16f605c9f457fd3354b0ad6b5 frontend.model.ort
5ac941f490cbe035b335b99a414cc393d62d4c6f9f2423495b286870d271d709 frontend.weights.ort
12915e76ebac7dd287c5ea63965d06103a53ba1ce242a4a34f318f3958c60c37 encoder.ort
3f2a287def57cc094367a0eec3c4f5fc36a32ec420e86764b696920991b20281 adapter.ort
642f6e21cd305be79342207c6f9e6b681d469d55bc48c72b27b84846fb71fd1e cross_kv.ort
193bb366492b74fc4ad338c6778e8d8eb916aaa11b5aa264f9057f4db7759486 decoder_kv.ort
6884b35fd6377d4c4d32336a0bc152f36b64d1e45b6503683cdc238250a8472d tokenizer.bin
EOF
