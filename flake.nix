{
  description = "SnailXR - Linux PCVR streaming server and tools for Meta Quest";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
    in
    {
      packages.${system}.default = pkgs.rustPlatform.buildRustPackage {
        pname = "snailxr";
        version = "0.3.0";
        src = self;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = with pkgs; [
          pkg-config
          cmake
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
          libxkbcommon
          wayland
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
          if [ -f "$out/lib/libsnail_vrclient.so" ]; then
            install -Dm755 "$out/lib/libsnail_vrclient.so" \
              "$out/lib/snailxr/openvr/bin/linux64/vrclient.so"
          fi
          wrapProgram $out/bin/snail-spout-bridge \
            --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.util-linux ]}
        '';

        meta = with pkgs.lib; {
          description = "PCVR streaming from Linux to Meta Quest";
          homepage = "https://github.com/stwbzy/SnailXR";
          license = with licenses; [ mit asl20 ];
          platforms = [ "x86_64-linux" ];
        };
      };

      nixosModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.services.snailxr;
          pkg = cfg.package;
        in
        {
          options.services.snailxr = {
            enable = lib.mkEnableOption "SnailXR PCVR host permissions, firewall, and capture helper";
            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
              description = "SnailXR package to install.";
            };
            openFirewall = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Open SnailXR LAN ports (39450/udp, 39451/tcp, 39452/udp).";
            };
            enableCaptureHelper = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Install privileged snail-capture wrapper with CAP_SYS_ADMIN for DRM KMS capture.";
            };
            enableUinput = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Grant active session users access to /dev/uinput for VR mouse/keyboard.";
            };
            enableQuestUdev = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Install udev rule for Meta Quest USB (idVendor 2833).";
            };
          };

          config = lib.mkIf cfg.enable {
            environment.systemPackages = [ pkg ];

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

            boot.kernelModules = lib.mkIf cfg.enableUinput [ "uinput" ];

            services.udev.extraRules = lib.concatStringsSep "\n" (
              lib.optional cfg.enableUinput
                ''KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", GROUP="input", MODE="0660", OPTIONS+="static_node=uinput"''
              ++ lib.optional cfg.enableQuestUdev
                ''SUBSYSTEM=="usb", ATTR{idVendor}=="2833", MODE="0660", TAG+="uaccess", GROUP="plugdev"''
            );
          };
        };
    };
}
