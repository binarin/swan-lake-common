{ ... }:
{
  flake.homeModules.swaync =
    { ... }:
    {
      key = "swan-lake-common.modules.home.swaync";
      services.swaync = {
        enable = true;
        settings = {
          positionX = "right";
          positionY = "bottom";
        };
      };
    };
}
