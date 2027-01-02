{
  description = "LiteParse: fast, lightweight PDF and document parsing with spatial text extraction";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        lib = pkgs.lib;

        pdfiumBuildRs = builtins.readFile ./crates/pdfium-sys/build.rs;

        pdfiumTag = builtins.head (
          builtins.elemAt
            (builtins.split ''const PDFIUM_RELEASE_TAG: &str = "([^"]+)";'' pdfiumBuildRs)
            1
        );

        pdfiumTagEncoded = builtins.replaceStrings [ "/" ] [ "%2F" ] pdfiumTag;

        pdfiumAsset =
          {
            "x86_64-linux" = "pdfium-linux-x64";
            "aarch64-linux" = "pdfium-linux-arm64";
          }.${system};

        pdfiumHash =
          let
            parts = builtins.split ''\("${pdfiumAsset}", "([0-9a-f]{64})"\),'' pdfiumBuildRs;
          in
          if builtins.length parts == 3 then
            "sha256:${builtins.head (builtins.elemAt parts 1)}"
          else
            throw "flake.nix: no sha256 for ${pdfiumAsset} in PDFIUM_SHA256 (crates/pdfium-sys/build.rs)";

        pdfium = pkgs.stdenv.mkDerivation {
          pname = "pdfium";
          version = builtins.replaceStrings [ "/" ] [ "-" ] pdfiumTag;
          __structuredAttrs = true;
          strictDeps = true;

          src = pkgs.fetchurl {
            url = "https://github.com/run-llama/pdfium-binaries/releases/download/${pdfiumTagEncoded}/${pdfiumAsset}.tgz";
            hash = pdfiumHash;
          };

          unpackPhase = ''
            mkdir source
            tar -xzf $src -C source
          '';
          sourceRoot = "source";

          installPhase = ''
            cp -r . $out
          '';
        };

        mkLiteparse =
          pkgs.rustPlatform.buildRustPackage (finalAttrs: {
            pname = "liteparse";
            version = (lib.importTOML ./crates/liteparse/Cargo.toml).package.version;
            __structuredAttrs = true;

            src = self;

            # tesseract-rs builds leptonica/tesseract from source itself; the
            # TESSERACT_RS_*_SRC variables in `env` below point it at the
            # nixpkgs sources, so nothing is downloaded in the sandbox. Its
            # build script already sets CMAKE_INSTALL_LIBDIR=lib.
            postPatch = ''
              # pdfium-sys tries to copy libpdfium into the (read-only in Nix) deps dir;
              # skip that best-effort packaging step, runtime uses PDFIUM_LIB_PATH.
              substituteInPlace crates/pdfium-sys/build.rs \
                --replace-fail 'if deps_dir.is_dir() {' 'if false && deps_dir.is_dir() {'

              zstdSysBuildRs=$(find "$cargoDepsCopy" -path '*/zstd-sys-*/build.rs' | head -n1)
              if [ -n "$zstdSysBuildRs" ]; then
                substituteInPlace "$zstdSysBuildRs" \
                  --replace-fail 'cfg!(feature = "pkg-config")' 'false' \
                  --replace-fail 'env::var_os("ZSTD_SYS_USE_PKG_CONFIG").is_some()' 'false'
              fi
            '';

            nativeBuildInputs = with pkgs; [
              cmake
              makeWrapper
              pkg-config
              writableTmpDirAsHomeHook
              which
              libreoffice
            ];

            buildInputs = with pkgs; [
              openssl
              aws-lc
              leptonica
              cacert
              libreoffice
              which
            ];

            cargoLock = {
              lockFile = ./Cargo.lock;
            };

            cargoBuildFlags = [
              "--package"
              "liteparse"
            ];
            cargoTestFlags = [
              "--package"
              "liteparse"
              "--"
              "--skip"
              "test_batch_session_owns_converted_source_for_its_lifetime"
              "--skip"
              "test_parse_office_doc_integration"
              "--skip"
              "test_parse_bytes_office_integration"
            ];
            cargoInstallFlags = [
              "--path"
              "crates/liteparse"
            ];
            doCheck = true;

            preBuild = ''
              # tesseract-rs stores its build cache (and tessdata) here; seed
              # tessdata from nixpkgs instead of letting it download any.
              export TESSERACT_RS_CACHE_DIR="$HOME/.tesseract-rs"
              mkdir -p "$TESSERACT_RS_CACHE_DIR/tessdata"
              cp ${pkgs.tesseract.languages.eng} "$TESSERACT_RS_CACHE_DIR/tessdata/eng.traineddata"
              cp ${pkgs.tesseract.languages.tur} "$TESSERACT_RS_CACHE_DIR/tessdata/tur.traineddata"
            '';

            env = {
              OPENSSL_NO_VENDOR = true;
              AWS_LC_SYS_USE_SYSTEM = "1";
              PDFIUM_INCLUDE_PATH = "${pdfium}/include";
              PDFIUM_LIB_PATH = "${pdfium}/lib";
              SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
              NIX_SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
              # Point tesseract-rs's bundled build at the nixpkgs sources and
              # keep it (and its tessdata step) offline in the sandbox.
              TESSERACT_RS_LEPTONICA_SRC = "${pkgs.leptonica.src}";
              TESSERACT_RS_TESSERACT_SRC = "${pkgs.tesseract.tesseractBase.src}";
              TESSERACT_RS_SKIP_TESSDATA = "1";
            };

            postInstall = ''
              wrapProgram $out/bin/lit \
                --set PDFIUM_LIB_PATH "${pdfium}/lib" \
                --set TESSDATA_PREFIX "${pkgs.tesseract}/share/tessdata" \
                --prefix PATH : "${pkgs.libreoffice}/bin"
            '';

            nativeInstallCheckInputs = [
              pkgs.versionCheckHook
            ];
            doInstallCheck = true;

            meta = {
              description = "Fast and lightweight document parser by LlamaIndex";
              homepage = "https://github.com/run-llama/liteparse";
              license = pkgs.lib.licenses.asl20;
              mainProgram = "lit";
              platforms = with pkgs.lib.platforms; linux;
            };
          });
      in
      {
        packages.default = mkLiteparse;
        packages.liteparse = mkLiteparse;

        apps.default = {
          type = "app";
          program = "${mkLiteparse}/bin/lit";
          meta = mkLiteparse.meta;
        };

        devShells.default = pkgs.mkShell {
          inputsFrom = [ mkLiteparse ];
          packages = [ pkgs.cargo pkgs.rustc ];
        };
      }
    );
}