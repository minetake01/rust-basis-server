#!/usr/bin/env bash
# Builds both servers and compares them. Needs Rust, the .NET 10 SDK and the "Basis Server" folder
# of BasisVR/Basis at the commit in upstream.txt, by default in parity/upstream.
#   parity/run.sh [--only=part of a scenario name] [--jobs=4]
set -euo pipefail
cd "$(dirname "$0")"
official=${BASIS_SERVER_DIR:-$PWD/upstream/Basis Server}

cargo build --release --locked --package basis-server --package basis-transport --example oracle --bins
[[ -d work/csharp ]] ||
  dotnet publish "$official/BasisServerConsole/BasisNetworkConsole.csproj" -c Release --nologo -v q -o work/csharp
dotnet build Parity.csproj -c Release --nologo -v q "-p:BasisServerDir=$official"

exe=
[[ ${OS:-} == Windows_NT ]] && exe=.exe
mkdir -p work
"../target/release/examples/oracle$exe" > work/oracle.txt
dotnet bin/Release/net10.0/Parity.dll --oracle=work/oracle.txt
dotnet bin/Release/net10.0/Parity.dll --csharp=work/csharp "--rust=../target/release/basis-server-rs$exe" "$@"
