//! The language reference, served in small pieces so an AI only loads what it
//! needs.

pub const OVERVIEW: &str = "\
One command per line: verb [name] key=value ... ('#' starts a comment).
Metres, +Y up, -Z forward, degrees. A node's position is its centre.
Scripts are atomic (an error changes nothing) and undo as one step.
  plane floor size=10,10 mat=wood
  table desk at=0,0,0
  for i 4
    chair at={cos($i*90)*1.3},0,{sin($i*90)*1.3} rot={-90-$i*90}
  end
  ls
Topics: help shapes | edit | materials | physics | game | anim | lang | query | defs";

const SHAPES: &str = "\
box size=x,y,z [bevel=r]      sphere r=      cylinder r= h= [top=]   cone r= h=
capsule r= h=                 torus r= t=    plane size=x,z [seg=]   wedge size=
lathe profile=r,y|r,y|...     extrude points=x,z|x,z|... h=          tube path=x,y,z|... r=
bezier size=x,z bulge=h (or points= 16 control points)
blob shapes=sphere:x,y,z:r|box:x,y,z:w,h,d|-sphere:... smooth=0.25 res=48
Modifiers: subdiv=2 mirror=x array=4:1,0,0 twist=90 taper=0.5 noise=strength,scale,seed
  extrude=top:0.3 inset=top:0.2 angle=35 (smooth shading)
Common: at= rot=deg|x,y,z scale= mat= color= parent= tag=a,b desc=\"...\" hidden
light [name] type=sun|point at= dir= color= power= range= size= (soft shadows:
  sun degrees, point radius)
camera [name] at= look=x,y,z|node fov= aperture=lens_radius focus=m (blur)
group name [children...] at=";

const EDIT: &str = "\
Targets: name, a.b (b inside a), leg* (wildcard), tag:chair, all.
set targets... key=value (any creation option; -spin or -subdiv removes)
move|rotate target x,y,z (relative)      resize target factor
delete targets...                        dup target [name] at= | by=
copy target n=3 step=dx,dy,dz            ring target n=8 r=3 [face]
parent child parent|none                 rename old new
scatter name generator|node n=30 area=x,z [seed=]
grid name generator|node count=x,z spacing=2
undo [n]   redo [n]   (on their own)";

const MATERIALS: &str = "\
mat=preset on any shape, or color=#rrggbb rough= metal= glow= checker=tile_m
glass=0..1 (see through) ior=1.5 coat=0..1 (clear lacquer).
mat name color= rough= metal= glow= glass= ...   defines or updates a material.
env sky=#.. horizon=#.. ambient=0.55 gravity=9.81 fog=0..1
Presets: default white black gray red orange yellow green blue purple wood
darkwood stone brick grass leaf sand snow water plastic ceramic rubber metal
chrome gold copper glow neon lava glass frosted diamond mirror carpaint
Glass, soft shadows, fog and depth of field show in path traced renders.";

const PHYSICS: &str = "\
body=static|dynamic|kinematic|none mass= bounce= friction= sensor breaks=m/s
  (shatters when hit faster)
body=cloth|soft|rope|fluid  stiffness=0..1 pin=top|left|corners|edges|ends
  tear=stretch (0.5 rips at +50%). cloth: planes or shells; soft: jelly;
  rope: a `tube`; fluid: fills the shape (put it inside solid walls).
joint=hinge|slider|ball|fixed|rope|spring to=name|world anchor=x,y,z axis=x,y,z
  limits=lo,hi motor=speed length= spring= damping=  (anchor relative to node;
  rope/spring: anchor is the hook when to=world)
emit=per_sec life=s speed= spread=deg particle=radius weight=   (along +Y)
env wind=x,y,z gravity=9.81
settle 3 [targets]   simulate and keep the result as the model (drape, drop)
sim 3                playtest and report; render with --sim s / view sim=s";

const GAME: &str = "\
Meshes are solid by default. body=dynamic|static|kinematic|none mass= bounce=
friction= sensor.
Behaviors: player[=speed] jump=height | collect[=points] | hazard | goal |
move=dx,dy,dz period=s | spin=deg_per_s | patrol=x,y,z|... speed= |
chase=node speed= | follow=node offset=x,y,z (camera follows) | lookat=node |
script=\"function update(self, dt) self.y = self.y + dt end\"
Lua: self.x/y/z rx/ry/rz sx/sy/sz t name destroy; input.left/right/forward/back/
jump/action; game.time/score; find(name); add_score(n); win(); log(text).
Longer code:   code Source/Scripts/x.lua ... endcode   then script=@Source/Scripts/x.lua
Keys in play: WASD/arrows, space jumps, E acts. Test with: sim 2:right 0.5:right+jump";

const ANIM: &str = "\
key targets... time [at=] [rot=] [scale=]    no channels = key the current pose
  [loop|once|pingpong] [linear]              (default: eased loop)
key door 0 rot=0        key door 1.5 rot=0,90,0 pingpong
key door 1.5 delete     set door -animate (remove all keys)
Animations play in the game and with `ult render --time`. Physics (dynamic
bodies) overrides keys.";

const LANG: &str = "\
let r 4          variables: $r, or r inside {expressions}
{expr}           + - * / % sin cos tan sqrt abs min max floor round rand(a,b) pi
for i 8 ... end  (or for i 2..6, for c red,blue,-1)   seed 7 (repeatable random)
def name p=default ... end             then: name instance at= rot= p=value
  Nodes made inside belong to the instance's group; reach them as instance.node.
scene name       switch to (or create) a scene      project \"Title\"
Keep reusable defs in project files: code Source/kit.ues ... endcode";

const QUERY: &str = "\
ls [pattern]      tree: name kind size @position material +behaviors
info name         shape parameters, bounds, children, behaviors
summary           counts, bounds, game overview
find [pattern] tag= kind= near=x,y,z r=
bounds [name]     collisions [name]     raycast from=x,y,z dir=x,y,z
mats  scenes  defs  sources [path]  stats
export [name]     scene as a script
sim 3 | sim 1:right 2:forward+jump     play the scene headless, report result";

pub fn help(topic: Option<&str>) -> &'static str {
    match topic {
        Some("shapes") => SHAPES,
        Some("edit") => EDIT,
        Some("materials" | "mats") => MATERIALS,
        Some("physics" | "body" | "joint") => PHYSICS,
        Some("game") => GAME,
        Some("anim" | "animation" | "key") => ANIM,
        Some("lang") => LANG,
        Some("query") => QUERY,
        Some("defs") => "Run `defs` to list generators and their parameters.",
        _ => OVERVIEW,
    }
}
