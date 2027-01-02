{
  description = "SnailXR - Linux PCVR streaming server and tools for Meta Quest";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      version = "0.4.1";

      # Libraries loaded dynamically via dlopen() at runtime by snail-server
      # (libpulse, libdbus, libpipewire, libvulkan; CUDA/NVENC live in /run/opengl-driver/lib).
      serverRuntimeLibs = with pkgs; [
        vulkan-loader
        libva
        libdrm
        libpulseaudio
        dbus
        pipewire
      ];

      # CLI tools invoked at runtime by snail-server / snailxr-doctor.
      serverRuntimeBins = with pkgs; [
        pulseaudio # pactl
        android-tools # adb
        libnotify # notify-send
        ffmpeg # clip export
        util-linux # nsenter
        dbus # dbus-monitor
      ];

      doctorRuntimeBins = with pkgs; [
        bash
        coreutils
        diffutils
        findutils
        gawk
        gnugrep
        gnused
        iproute2
        libva-utils # vainfo
        pulseaudio # pactl
        vulkan-tools # vulkaninfo
      ];

      hubRuntimeLibs = with pkgs; [
        wayland
        libxkbcommon
        libGL
        vulkan-loader
        xorg.libX11
        xorg.libXcursor
        xorg.libXi
        xorg.libXrandr
      ];

      snailxr = pkgs.rustPlatform.buildRustPackage {
        pname = "snailxr";
        inherit version;
        src = self;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = with pkgs; [
          pkg-config
          makeWrapper
        ];

        buildInputs = with pkgs; [
          libva
          libdrm
          nv-codec-headers-12
          vulkan-loader
          libpulseaudio
          dbus
          pipewire
        ];

        cargoBuildFlags = [
          "-p" "snail-server"
          "-p" "snail-capture"
          "-p" "snail-spout-bridge"
          "-p" "snail-vrclient"
          "-p" "snail-openxr-provider"
        ];

        doCheck = false;

        postInstall = ''
          vrclient_so=""
          if [ -f "$out/lib/libsnail_vrclient.so" ]; then
            vrclient_so="$out/lib/libsnail_vrclient.so"
          else
            vrclient_so="$(find target -maxdepth 3 -type f -name 'libsnail_vrclient.so' | head -n 1 || true)"
          fi
          if [ -z "$vrclient_so" ]; then
            echo "error: libsnail_vrclient.so was not produced by cargo build" >&2
            exit 1
          fi
          install -Dm755 "$vrclient_so" "$out/lib/snailxr/openvr/bin/linux64/vrclient.so"
          : > "$out/lib/snailxr/openvr/bin/version.txt"
          install -Dm755 tools/dist/vrpathreg.sh "$out/lib/snailxr/openvr/bin/vrpathreg.sh"

          openxr_so=""
          if [ -f "$out/lib/libsnail_openxr_provider.so" ]; then
            openxr_so="$out/lib/libsnail_openxr_provider.so"
          else
            openxr_so="$(find target -maxdepth 3 -type f -name 'libsnail_openxr_provider.so' | head -n 1 || true)"
          fi
          if [ -n "$openxr_so" ]; then
            install -Dm755 "$openxr_so" "$out/lib/snailxr/openxr/libsnailxr_openxr.so"
            mkdir -p "$out/share/openxr/1"
            cat > "$out/lib/snailxr/openxr/snailxr_openxr.json" <<EOF
          {
            "file_format_version": "1.0.0",
            "runtime": {
              "name": "SnailXR OpenXR Runtime",
              "library_path": "$out/lib/snailxr/openxr/libsnailxr_openxr.so",
              "functions": {
                "xrNegotiateLoaderRuntimeInterface": "xrNegotiateLoaderRuntimeInterface"
              }
            }
          }
          EOF
            cp "$out/lib/snailxr/openxr/snailxr_openxr.json" "$out/share/openxr/1/snailxr_openxr.json"
          fi

          install -Dm644 tools/dist/lib/common.sh "$out/lib/snailxr/lib/common.sh"
          install -Dm755 tools/dist/snailxr-doctor "$out/lib/snailxr/snailxr-doctor"
          install -Dm755 tools/dist/snailxr-zink "$out/lib/snailxr/snailxr-zink"
          printf '%s\n' "${version}" > "$out/lib/snailxr/VERSION"

          makeWrapper "$out/lib/snailxr/snailxr-doctor" "$out/bin/snailxr-doctor" \
            --prefix PATH : "${pkgs.lib.makeBinPath doctorRuntimeBins}"
          makeWrapper "$out/lib/snailxr/snailxr-zink" "$out/bin/snailxr-zink" \
            --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.bash pkgs.coreutils ]}"

          # Per-user setup helper: copies vrclient.so and OpenXR runtime into
          # ~/.local/share/snailxr/current so Steam's pressure-vessel container
          # can read them and nixos-rebuild/GC never invalidates openvrpaths.vrpath.
          cat > "$out/bin/snailxr-setup-nixos" <<'EOF'
          #!${pkgs.bash}/bin/bash
          set -euo pipefail

          PKG_ROOT="@out@"
          DATA_HOME="''${XDG_DATA_HOME:-$HOME/.local/share}"
          CFG_HOME="''${XDG_CONFIG_HOME:-$HOME/.config}"
          CURRENT="$DATA_HOME/snailxr/current"
          REGISTER_OPENXR=0
          UNREGISTER=0

          for arg in "$@"; do
            case "$arg" in
              --register-openxr) REGISTER_OPENXR=1 ;;
              --unregister) UNREGISTER=1 ;;
              -h|--help)
                cat <<'HELP'
          Usage: snailxr-setup-nixos [--register-openxr | --unregister]

          Syncs SnailXR's OpenVR and OpenXR runtimes into ~/.local/share/snailxr/current
          (so Steam/Proton pressure-vessel can load them cleanly on NixOS) and registers
          ~/.config/openvr/openvrpaths.vrpath.
          HELP
                exit 0
                ;;
              *)
                echo "snailxr-setup-nixos: unknown option: $arg" >&2
                exit 2
                ;;
            esac
          done

          if [ "$UNREGISTER" -eq 1 ]; then
            "$PKG_ROOT/lib/snailxr/openvr/bin/vrpathreg.sh" removeruntime "$CURRENT/openvr" || true
            echo "Unregistered SnailXR OpenVR runtime ($CURRENT/openvr)."
            exit 0
          fi

          mkdir -p "$CURRENT/bin" "$CURRENT/openvr/bin/linux64" "$CURRENT/openxr" "$DATA_HOME/snailxr/run"

          install -m755 "$PKG_ROOT/lib/snailxr/openvr/bin/linux64/vrclient.so" \
            "$CURRENT/openvr/bin/linux64/vrclient.so"
          install -m644 "$PKG_ROOT/lib/snailxr/openvr/bin/version.txt" \
            "$CURRENT/openvr/bin/version.txt"
          install -m755 "$PKG_ROOT/lib/snailxr/openvr/bin/vrpathreg.sh" \
            "$CURRENT/openvr/bin/vrpathreg.sh"
          install -m644 "$PKG_ROOT/lib/snailxr/VERSION" "$CURRENT/VERSION"

          ln -sfn "$PKG_ROOT/bin/snail-server" "$CURRENT/bin/snail-server"
          ln -sfn "$PKG_ROOT/bin/snail-spout-bridge" "$CURRENT/bin/snail-spout-bridge"
          if [ -x /run/wrappers/bin/snail-capture ]; then
            ln -sfn /run/wrappers/bin/snail-capture "$CURRENT/bin/snail-capture"
          else
            ln -sfn "$PKG_ROOT/bin/snail-capture" "$CURRENT/bin/snail-capture"
          fi

          if [ -f "$PKG_ROOT/lib/snailxr/openxr/libsnailxr_openxr.so" ]; then
            install -m755 "$PKG_ROOT/lib/snailxr/openxr/libsnailxr_openxr.so" \
              "$CURRENT/openxr/libsnailxr_openxr.so"
            cat > "$CURRENT/openxr/snailxr_openxr.json" <<JSON
          {
            "file_format_version": "1.0.0",
            "runtime": {
              "name": "SnailXR OpenXR Runtime",
              "library_path": "$CURRENT/openxr/libsnailxr_openxr.so",
              "functions": {
                "xrNegotiateLoaderRuntimeInterface": "xrNegotiateLoaderRuntimeInterface"
              }
            }
          }
          JSON
            if [ "$REGISTER_OPENXR" -eq 1 ]; then
              mkdir -p "$CFG_HOME/openxr/1"
              ln -sfn "$CURRENT/openxr/snailxr_openxr.json" "$CFG_HOME/openxr/1/active_runtime.json"
            fi
          fi

          "$CURRENT/openvr/bin/vrpathreg.sh" setruntime "$CURRENT/openvr"
          echo "SnailXR NixOS runtime registered at $CURRENT/openvr"
          echo "Run 'snailxr-doctor' to verify your setup, then 'systemctl --user start snailxr' or 'snail-server serve'."
          EOF
          substituteInPlace "$out/bin/snailxr-setup-nixos" --replace-fail "@out@" "$out"
          chmod 755 "$out/bin/snailxr-setup-nixos"
          wrapProgram "$out/bin/snailxr-setup-nixos" \
            --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.bash pkgs.coreutils pkgs.gawk pkgs.diffutils ]}"

          # Wrap snail-server so dlopen() finds Vulkan/VA-API/Pulse/D-Bus/PipeWire/CUDA
          # and CLI helpers (pactl, adb, notify-send, ffmpeg) are on PATH.
          # Do NOT wrap snail-capture: security.wrappers applies file capabilities to the ELF directly.
          wrapProgram "$out/bin/snail-server" \
            --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath serverRuntimeLibs}:/run/opengl-driver/lib" \
            --prefix PATH : "${pkgs.lib.makeBinPath serverRuntimeBins}"

          wrapProgram "$out/bin/snail-spout-bridge" \
            --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.util-linux ]}"
        '';

        meta = with pkgs.lib; {
          description = "PCVR streaming from Linux to Meta Quest";
          homepage = "https://github.com/stwbzy/SnailXR";
          license = with licenses; [ mit asl20 ];
          platforms = [ "x86_64-linux" ];
          mainProgram = "snail-server";
        };
      };

      snailxrHub = pkgs.rustPlatform.buildRustPackage {
        pname = "snailxr-hub";
        inherit version;
        src = self;
        cargoRoot = "apps/snailxr-hub";
        buildAndTestSubdir = "apps/snailxr-hub";
        cargoLock.lockFile = ./apps/snailxr-hub/Cargo.lock;

        nativeBuildInputs = with pkgs; [
          pkg-config
          makeWrapper
        ];

        buildInputs = hubRuntimeLibs ++ [ pkgs.dbus ];

        doCheck = false;

        postInstall = ''
          install -Dm644 tools/dist/snailxr-server.desktop \
            "$out/share/applications/io.github.stwbzy.snailxr.server.desktop"
          install -Dm644 tools/dist/snailxr-server.svg \
            "$out/share/icons/hicolor/scalable/apps/io.github.stwbzy.snailxr.server.svg"
          install -Dm644 tools/dist/snailxr-server.png \
            "$out/share/icons/hicolor/256x256/apps/io.github.stwbzy.snailxr.server.png"

          wrapProgram "$out/bin/snailxr-hub" \
            --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath hubRuntimeLibs}:/run/opengl-driver/lib" \
            --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.android-tools pkgs.pulseaudio pkgs.util-linux pkgs.bash ]}"
        '';

        meta = with pkgs.lib; {
          description = "SnailXR Server desktop control panel and system tray app";
          homepage = "https://github.com/stwbzy/SnailXR";
          license = with licenses; [ mit asl20 ];
          platforms = [ "x86_64-linux" ];
          mainProgram = "snailxr-hub";
        };
      };
    in
    {
      packages.${system} = {
        default = snailxr;
        inherit snailxr;
        snailxr-hub = snailxrHub;
      };

      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = with pkgs; [
          cargo
          rustc
          rustfmt
          clippy
          pkg-config
          cmake
        ];
        buildInputs = serverRuntimeLibs ++ hubRuntimeLibs ++ [ pkgs.nv-codec-headers-12 ];
        LD_LIBRARY_PATH = "${pkgs.lib.makeLibraryPath (serverRuntimeLibs ++ hubRuntimeLibs)}:/run/opengl-driver/lib";
      };

      nixosModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.services.snailxr;
          pkg = cfg.package;
        in
        {
          options.services.snailxr = {
            enable = lib.mkEnableOption "SnailXR PCVR host permissions, user service, and capture helper";
            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
              description = "SnailXR server and runtime package to install.";
            };
            enableHub = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = ''
                Also install the SnailXR Server desktop GUI and tray app (snailxr-hub).
                If you launch snailxr-hub to manage the server, set enableUserService = false
                so two servers do not compete for ports 39450-39452.
              '';
            };
            hubPackage = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.snailxr-hub;
              description = "SnailXR Hub desktop package to install when enableHub is true.";
            };
            enableUserService = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Install systemd user units for snail-server (and snail-capture when enabled).";
            };
            openFirewall = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = ''
                Open SnailXR ports (39450/udp, 39451/tcp, 39452/udp) on all firewall interfaces.
                Keep false on untrusted/public networks and open ports only on your LAN interface instead.
              '';
            };
            enableCaptureHelper = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = ''
                Install privileged /run/wrappers/bin/snail-capture with CAP_SYS_ADMIN for zero-overhead DRM/KMS desktop capture.
                Desktop viewing also works without this option via xdg-desktop-portal + PipeWire.
              '';
            };
            enableUinput = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Enable /dev/uinput and grant active session users access for VR mouse, keyboard, and virtual gamepad.";
            };
            enableQuestUdev = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Install udev rules granting active session users USB/ADB access to standalone VR headsets (Meta Quest, PICO, HTC Vive, Samsung Galaxy XR, Google Android XR, Valve Steam Frame).";
            };
            enableStandablePorts = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = "Reserve ephemeral TCP ports 39741-39742 via sysctl for Standable FBE.";
            };
          };

          config = lib.mkIf cfg.enable {
            environment.systemPackages = [ pkg ] ++ lib.optional cfg.enableHub cfg.hubPackage;

            environment.sessionVariables = lib.mkIf cfg.enableCaptureHelper {
              SNAILXR_CAPTURE_PREFIX = "/run/wrappers/bin";
            };

            networking.firewall = lib.mkIf cfg.openFirewall {
              allowedTCPPorts = [ 39451 ];
              allowedUDPPorts = [ 39450 39452 ];
            };

            security.wrappers.snail-capture = lib.mkIf cfg.enableCaptureHelper {
              source = "${pkg}/bin/snail-capture";
              owner = "root";
              group = "root";
              capabilities = "cap_sys_admin+ep";
            };

            hardware.uinput.enable = lib.mkIf cfg.enableUinput true;

            boot.kernel.sysctl = lib.mkIf cfg.enableStandablePorts {
              "net.ipv4.ip_local_reserved_ports" = lib.mkDefault "39741-39742";
            };

            services.udev.extraRules = lib.concatStringsSep "\n" (
              lib.optional cfg.enableUinput
                ''KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", MODE="0660", OPTIONS+="static_node=uinput"''
              ++ lib.optionals cfg.enableQuestUdev [
                ''SUBSYSTEM=="usb", ATTR{idVendor}=="2833", MODE="0660", TAG+="uaccess"'' # Meta Quest
                ''SUBSYSTEM=="usb", ATTR{idVendor}=="2d40", MODE="0660", TAG+="uaccess"'' # ByteDance PICO
                ''SUBSYSTEM=="usb", ATTR{idVendor}=="0bb4", MODE="0660", TAG+="uaccess"'' # HTC Vive Focus / XR Elite
                ''SUBSYSTEM=="usb", ATTR{idVendor}=="04e8", MODE="0660", TAG+="uaccess"'' # Samsung Galaxy XR
                ''SUBSYSTEM=="usb", ATTR{idVendor}=="18d1", MODE="0660", TAG+="uaccess"'' # Google / Android XR
                ''SUBSYSTEM=="usb", ATTR{idVendor}=="28de", MODE="0660", TAG+="uaccess"'' # Valve Steam Frame
              ]
            );

            systemd.user.services.snailxr = lib.mkIf cfg.enableUserService {
              description = "SnailXR PC streaming server";
              documentation = [ "https://github.com/stwbzy/SnailXR" ];
              after = [
                "graphical-session.target"
                "pipewire-pulse.socket"
                "pipewire-pulse.service"
                "wireplumber.service"
                "pulseaudio.socket"
                "pulseaudio.service"
              ];
              partOf = [ "graphical-session.target" ];
              wantedBy = [ "graphical-session.target" ];
              serviceConfig = {
                Type = "simple";
                Environment = [ "SNAILXR_SERVE_ARGS=" ];
                EnvironmentFile = "-%h/.config/snailxr/service.env";
                ExecStart = "${pkg}/bin/snail-server serve $SNAILXR_SERVE_ARGS";
                StandardInput = "null";
                Restart = "on-failure";
                RestartSec = 3;
                TimeoutStopSec = 15;
              };
            };

            systemd.user.services.snailxr-capture = lib.mkIf (cfg.enableUserService && cfg.enableCaptureHelper) {
              description = "SnailXR desktop capture helper";
              documentation = [ "https://github.com/stwbzy/SnailXR" ];
              after = [ "graphical-session.target" ];
              partOf = [ "snailxr.service" ];
              before = [ "snailxr.service" ];
              wantedBy = [ "snailxr.service" ];
              serviceConfig = {
                Type = "simple";
                Environment = [ "SNAILXR_CAPTURE_ARGS=" ];
                EnvironmentFile = "-%h/.config/snailxr/service.env";
                ExecStart = "/run/wrappers/bin/snail-capture serve $SNAILXR_CAPTURE_ARGS";
                Restart = "on-failure";
                RestartSec = 5;
              };
            };
          };
        };
    };
}
