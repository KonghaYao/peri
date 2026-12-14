import { mount } from "nsh";
import { Window } from "nsh/desktop";
import { Workbench } from "./src/ui/shell/Workbench";

mount(() => (
  <Window id="main" title="Peri" defaultSize={{ width: 1365, height: 900 }}>
    {Workbench}
  </Window>
));
