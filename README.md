# psobench

Banc de test de compilation de pipelines Direct3D 12.

Tu lui donnes un dossier de shaders HLSL. Il compile chacun avec `dxc`, puis demande au pilote graphique de créer le pipeline correspondant, dans un processus séparé par pipeline. Si le compilateur du pilote plante ou se bloque, seul ce processus est perdu, et psobench te dit quel shader en est la cause.

## À quoi ça sert

Quand un jeu ou un moteur plante pendant la compilation des shaders, le plantage a lieu dans le pilote, pas dans le programme. Le trouver à la main est pénible : il faut deviner lequel des centaines de pipelines est en cause. psobench isole chaque pipeline et donne, pour chacun :

- s'il a été créé, et en combien de temps ;
- sinon, l'erreur rendue par le pilote ;
- en cas de plantage, le code de l'exception et le module fautif (par exemple `amdxc64.dll`) ;
- en cas de blocage, le dépassement du délai.

Le dossier de sortie garde le DXIL, la signature racine et un fichier `job.json` par pipeline. Un pipeline fautif se rejoue seul, ce qui fait un cas minimal à joindre à un rapport de bug.

## Premier essai

Il faut Windows avec Direct3D 12, [Rust](https://rustup.rs) et git. Une carte graphique n'est pas indispensable : le rendu logiciel de Microsoft, présent sur toute machine Windows, se teste comme une autre carte.

```
git clone https://github.com/NobodyHeree/psobench
cd psobench
```

Le compilateur de shaders de Microsoft, `dxc`, ne vient pas avec le dépôt. Télécharge `dxc_2026_11_26.zip` dans la publication `v1.10.2611` de `microsoft/DirectXShaderCompiler`, et extrais-le dans `tools\dxc` : tu dois obtenir `tools\dxc\bin\x64\dxcompiler.dll`. C'est la version sur laquelle les tests tournent. Avec l'outil `gh`, en PowerShell :

```
gh release download v1.10.2611 --repo microsoft/DirectXShaderCompiler --pattern dxc_2026_11_26.zip --dir $env:TEMP
Expand-Archive $env:TEMP\dxc_2026_11_26.zip -DestinationPath tools\dxc
```

Puis compile, liste les cartes et lance le banc sur les shaders d'exemple :

```
cargo build --release
target\release\psobench.exe list
target\release\psobench.exe run shaders
```

`list` donne les cartes et leur pilote :

```
 0  AMD Radeon RX 7900 XTX  [AMD 1002:744C]  24 Go  pilote 32.0.32031.5009
 1  AMD Radeon(TM) Graphics  [AMD 1002:164E]  0 Go  pilote 32.0.21045.35002
 2  Microsoft Basic Render Driver  [Microsoft 1414:008C]  0 Go  pilote 10.0.26100.10248  (logicielle)
```

`run` teste la première de la liste, sauf demande contraire (`--adapter 2`, ou `--adapter "Basic Render"`) :

```
Carte   : AMD Radeon RX 7900 XTX [1002:744C], pilote 32.0.32031.5009
dxc     : 1.10 (tools\dxc\bin\x64\dxcompiler.dll)
Dossier : shaders (7 pipeline(s), Shader Model 6.6)

  pipeline    type       résultat          temps  détail
  boucles     calcul     réussi          13.0 ms
  indexation  graphique  réussi           8.1 ms  vertex shader généré
  maillage    maillage   réussi          18.8 ms  pixel shader généré
  rayons      calcul     réussi          57.5 ms
  tas_direct  calcul     réussi           6.2 ms
  triangle    graphique  réussi          10.0 ms
  vagues      calcul     réussi           6.7 ms

Bilan : 7 réussi(s)
Cache contourné : les points d'entrée portent le suffixe _f094f97e, le pilote ne les a donc jamais vus.
Rapport : psobench-out\rapport.json
```

Une ligne par pipeline. Le temps est celui du seul appel qui crée le pipeline, c'est-à-dire le temps que le pilote met à compiler.

Quand un pipeline fait planter le pilote, sa ligne le dit, les autres pipelines sont testés quand même, et le code de sortie vaut 1 :

```
  vagues      calcul     PLANTÉ                   0xC0000005 (violation d'accès) dans psobench.exe+0x569DD

Bilan : 6 réussi(s), 1 planté(s)
Rejouer vagues : psobench --child "C:\code\psobench\psobench-out\vagues\job.json"
```

Ce plantage est simulé (voir « Vérifier le banc lui-même »), d'où `psobench.exe` comme module fautif. Avec un vrai défaut du pilote, on lit à cet endroit le nom de sa DLL.

## Utilisation

```
psobench list
psobench run shaders
psobench run shaders --adapter "RX 7900" --timeout 30 --validate
psobench reduce shaders\fautif.cs.hlsl
psobench import C:\code\un-moteur\shaders corpus
```

| Option | Effet |
| --- | --- |
| `--adapter <n ou texte>` | Carte à tester : numéro donné par `list`, ou partie du nom. Par défaut, la plus puissante. |
| `--timeout <secondes>` | Délai avant de déclarer un pipeline bloqué. Par défaut, 60. |
| `--sm <6_x>` | Shader Model par défaut. Par défaut, 6_6. |
| `--dxc <chemin>` | Dossier ou fichier de `dxcompiler.dll`. |
| `--out <dossier>` | Dossier des binaires et du rapport. Par défaut, `psobench-out`. |
| `--validate` | Active la couche de débogage D3D12, qui explique les refus. Demande les outils graphiques de Windows. |
| `--keep-cache` | Laisse le cache de shaders du pilote répondre. |
| `--define <NOM[=VALEUR]>` | Pour `import` : macro donnée au préprocesseur. Se répète. |
| `--include <dossier>` | Pour `import` : dossier où chercher les `#include`. Se répète. |

Le code de sortie vaut 1 si au moins un pipeline a planté, s'est bloqué ou a fait perdre la carte.

## Le cache du pilote

Un pilote garde sur disque les pipelines qu'il a déjà compilés. Au second passage, il les ressort sans faire travailler son compilateur : le test ne teste alors plus rien, et le temps affiché tombe autour d'une milliseconde.

Par défaut, psobench ajoute donc un suffixe différent à chaque lancement au nom du point d'entrée de chaque shader (`main` devient `main_9a9c1bcb`). Le code est le même, mais le binaire change, et le pilote le compile à neuf. La source n'est pas modifiée : le renommage passe par une macro donnée à `dxc`.

`--keep-cache` désactive ce suffixe, pour mesurer ce que voit un programme au second lancement.

## Nommer les shaders

| Fichier | Pipeline |
| --- | --- |
| `nom.cs.hlsl` | calcul |
| `nom.vs.hlsl` et `nom.ps.hlsl` | graphique |
| `nom.ps.hlsl` seul | graphique, avec un vertex shader généré d'après les entrées du pixel shader |
| `nom.vs.hlsl` seul | graphique, profondeur seule, s'il sort une `SV_Position` |
| `nom.mesh.hlsl` et `nom.ps.hlsl` | maillage |
| `nom.mesh.hlsl` seul | maillage, avec un pixel shader généré d'après les sorties du mesh shader |
| `nom.as.hlsl`, à côté de `nom.mesh.hlsl` | le même pipeline de maillage, précédé de son étape d'amplification |

Le point d'entrée est `main`. Une ligne de commentaire en tête de fichier change les réglages d'un shader :

```hlsl
// psobench: entry=CSMain sm=6_5 define=QUALITE=2
```

La signature racine, la disposition des sommets et les formats des cibles de rendu sont déduits des shaders eux-mêmes. Il n'y a rien à déclarer.

Le vertex shader généré reprend les entrées du pixel shader une à une : même sémantique, même registre, même précision (`min16float` compris), distances de découpe comprises. Il est gardé dans le dossier de sortie, sous le nom `vs_genere.hlsl`.

### Mesh shaders

Un mesh shader se compile avec le profil `ms_6_x`, son étape d'amplification avec `as_6_x` : il faut le Shader Model 6.5 au moins, ce que le réglage par défaut (6.6) couvre. Un pipeline de maillage n'a ni vertex shader ni disposition de sommets. Direct3D 12 ne le décrit pas par la structure habituelle mais par un flux de sous-objets, passé à `CreatePipelineState` : c'est ce que psobench écrit.

Un mesh shader seul reçoit un pixel shader généré, qui lit tout ce que le mesh shader sort par sommet, pour que le pilote n'ait rien à écarter. Il est gardé sous le nom `ps_genere.hlsl`. Deux cas à part :

- un mesh shader qui ne sort qu'une position n'a rien qu'un pixel shader lirait. Le pipeline est alors créé sans pixel shader ni cible de rendu, pour la profondeur seule, comme une passe d'ombre ;
- si les sorties ne se laissent pas relire telles quelles, le pixel shader généré n'a pas d'entrée, et le détail le dit.

Avec un vrai `nom.ps.hlsl`, psobench vérifie que le mesh shader l'alimente : ses sorties par sommet se lient au registre près, comme celles d'un vertex shader, et ses sorties par primitive (`out primitives`) par leur sémantique.

Un même `nom.ps.hlsl` peut servir un `nom.vs.hlsl` et un `nom.mesh.hlsl` : les deux pipelines s'appellent alors `nom.vs` et `nom.mesh`. Un `nom.as.hlsl` sans mesh shader du même nom est signalé et laissé de côté. Sur une carte qui ne connaît pas les mesh shaders, le pipeline sort « non tenté ».

## Importer les shaders d'un autre projet

Un vrai projet ne range pas ses shaders comme psobench les attend : en-têtes partagés, chemins d'inclusion réglés ailleurs, plusieurs points d'entrée par fichier, noms sortis de macros. `import` lit un tel dossier et en écrit un autre, que `run` prend tel quel :

```
psobench import C:\code\un-moteur\shaders corpus
psobench run corpus
```

Pour chaque fichier `.hlsl` du dossier source, sous-dossiers compris :

1. `dxc` déroule le fichier avec son préprocesseur. Les `#include` et les macros disparaissent : il reste un texte autonome, celui que le compilateur voit vraiment.
2. psobench y cherche les points d'entrée. Les attributs décident d'abord (`[shader("...")]`, `[numthreads]`, `[outputtopology]` pour un mesh shader, un appel à `DispatchMesh` pour une étape d'amplification), puis les sémantiques (une sortie `SV_Target` fait un pixel shader, une sortie `SV_Position` un vertex shader), puis le nom de la fonction ou du fichier (`VSMain`, `fooPS.hlsl`). Une fonction appelée par une autre n'est jamais un point d'entrée, et un fichier qui a un `main` n'a que lui.
3. Chaque point d'entrée est écrit dans son propre fichier, sans les fonctions qu'il n'atteint pas, et compilé une fois pour vérifier qu'il tient debout.

Les fichiers reçoivent un nom court et unique, tiré du fichier d'origine et du point d'entrée. Un vertex shader et un pixel shader vont ensemble quand ils viennent du même fichier, ou de deux fichiers voisins nommés `fooVS.hlsl` et `fooPS.hlsl`, et seulement si les sorties de l'un couvrent les entrées de l'autre. Un mesh shader prend de la même façon le pixel shader qu'il alimente (`fooMS.hlsl` et `fooPS.hlsl`), et l'étape d'amplification voisine (`fooAS.hlsl`) s'il attend une charge (`payload`). Une étape d'amplification qu'aucun mesh shader ne suit n'est pas écrite. La première ligne dit d'où vient le texte, précédée d'une ligne `// psobench:` quand le point d'entrée n'est pas `main`.

Quand un en-tête reste introuvable, parce que le projet d'origine réglait ce chemin dans son système de construction, psobench le cherche par son nom dans le dossier source, au plus près du fichier qui le demande. `--include` ajoute un dossier à la main, `--define` une macro : un projet qui tire dix variantes d'un même fichier s'importe en dix passes, vers dix dossiers.

Le bilan dit ce qui a été laissé de côté, et pourquoi : étape que psobench ne teste pas encore (géométrie, tessellation, lancer de rayons, et les vertex shaders sans position qui les alimentent), fichier sans point d'entrée, refus de `dxc`. Le détail complet va dans `import.json`, dans le dossier de destination. La destination doit être vide, ou remplie par un import précédent, dont les fichiers sont alors remplacés.

Mesuré sur deux projets libres, avec une Radeon RX 7900 XTX :

| Source | Fichiers | Shaders importés | Pipelines | Créés par le pilote |
| --- | --- | --- | --- | --- |
| `turanszkij/WickedEngine`, dossier `WickedEngine/shaders` | 319 | 314 | 290 | 290 |
| `microsoft/DirectX-Graphics-Samples` | 376 | 391 | 312 | 312 |

Dont 8 pipelines de maillage pour le premier et 7 pour le second, où figurent les quatre exemples `D3D12MeshShaders` de Microsoft. Le rendu logiciel de Microsoft crée lui aussi ces 602 pipelines.

Les fichiers importés restent l'œuvre de leurs auteurs, et sous leur licence. Le préprocesseur retire les commentaires, donc aussi les en-têtes de licence : garde un corpus importé pour toi, ou vérifie la licence d'origine avant de le publier.

## Lire les résultats

| Résultat | Sens |
| --- | --- |
| réussi | Le pipeline a été créé. |
| refusé | Le pilote a rendu une erreur. Avec `--validate`, le détail dit pourquoi. |
| PLANTÉ | Le processus est mort pendant la création. C'est un bug du pilote. |
| BLOQUÉ | Aucune réponse dans le délai. |
| CARTE PERDUE | Le pilote a réinitialisé la carte. |
| non tenté | Le périphérique ou la signature racine n'ont pas pu être créés, ou la carte ne connaît pas les mesh shaders. |
| ignoré | Erreur HLSL, ou cas que psobench ne sait pas encore préparer. |

Le rapport complet est écrit dans `psobench-out/rapport.json`, avec la carte, la version du pilote et celle de `dxc`. Deux rapports faits avec deux pilotes différents se comparent ligne à ligne.

## Réduire un shader fautif

Un shader de mille lignes qui fait planter un pilote ne dit pas où est le problème. `reduce` retire des lignes tant que le défaut reste exactement le même, et rend ce qui suffit à le reproduire :

```
psobench reduce shaders\fautif.cs.hlsl
```

Le défaut à garder est celui du premier essai : même résultat, même code d'erreur, même module fautif. Un plantage, un blocage, une carte perdue et un refus se réduisent tous. La réduction procède en trois gestes, répétés jusqu'à ce que plus rien ne parte :

1. retirer les commentaires et les lignes vides ;
2. retirer des tranches de lignes voisines, de la moitié du fichier jusqu'à la ligne seule ;
3. retirer des blocs entiers, ou seulement leurs accolades quand leur contenu doit rester.

Le résultat va dans `psobench-out\reduit`, avec les autres étapes du pipeline telles quelles et les en-têtes que ces fichiers incluent : ce dossier se relit avec `psobench run`, et se joint à un rapport de bug. Sur les exemples, un shader de 59 lignes dont le défaut tenait à un appel de fonction est ramené à 15 lignes en 138 essais, dont 24 seulement vont jusqu'à la carte : une source amputée compile rarement, et `dxc` l'écarte avant.

Quand un pipeline compte plusieurs étapes (vertex et pixel, ou amplification, mesh et pixel), seul le fichier donné est réduit. Une ligne de réglages `// psobench:` n'est jamais retirée.

## Vérifier le banc lui-même

Un pilote qui plante sur commande, ça ne se trouve pas. Pour vérifier que psobench reconnaît bien un plantage ou un blocage, la variable `PSOBENCH_SIMULATE` fait jouer ce rôle au processus enfant :

```
$env:PSOBENCH_SIMULATE = "crash"; psobench run shaders
$env:PSOBENCH_SIMULATE = "hang";  psobench run shaders --timeout 3
```

Tous les pipelines doivent sortir PLANTÉ, puis BLOQUÉ. Avec `crash-if:TEXTE` ou `hang-if:TEXTE`, seuls les pipelines dont la source contient TEXTE sont touchés, ce qui permet d'essayer la réduction :

```
$env:PSOBENCH_SIMULATE = "crash-if:WavePrefixSum"; psobench reduce shaders\vagues.cs.hlsl
```

## Comment c'est fait

psobench est un seul programme qui joue deux rôles.

Lancé normalement, il est le **parent**. Il lit les shaders, les compile avec `dxc` et prépare chaque pipeline. Il ne crée jamais de périphérique Direct3D 12 : le compilateur du pilote ne tourne donc pas dans ce processus. S'il plante ou se bloque, le parent est toujours là pour le constater.

Relancé par le parent avec `--child`, il est l'**enfant**. Il ouvre la carte, crée un seul pipeline, répond et s'arrête. C'est le seul endroit où le pilote compile.

Pour chaque pipeline, `run` enchaîne ces étapes :

1. Le parent compile les shaders en DXIL avec `dxc`, et demande à `dxc` ce qu'ils déclarent : ressources, entrées, sorties.
2. Il en déduit la signature racine, la disposition des sommets et les formats des cibles de rendu, puis écrit le tout dans le dossier du pipeline : les fichiers `.dxil`, `racine.bin` et `job.json`.
3. Il lance `psobench --child job.json` et attend, pas plus longtemps que le délai.
4. L'enfant crée le périphérique sur la carte demandée, puis le pipeline : `CreateComputePipelineState`, `CreateGraphicsPipelineState`, ou `CreatePipelineState` et son flux de sous-objets pour un pipeline de maillage. Il chronomètre ce seul appel et répond par une ligne de JSON.
5. Le parent classe ce qu'il a vu :

| Ce que le parent observe | Résultat |
| --- | --- |
| L'enfant répond que le pipeline est créé | réussi |
| L'enfant répond avec une erreur du pilote | refusé, ou CARTE PERDUE si le périphérique a été retiré |
| L'enfant meurt avec un code d'exception | PLANTÉ |
| Aucune réponse avant le délai : le parent arrête l'enfant | BLOQUÉ |
| L'enfant n'a pas pu aller jusqu'au pipeline | non tenté |

Un enfant qui plante écrit, juste avant de mourir, le code de l'exception et le module où elle s'est produite. C'est ce qui permet au rapport de nommer la DLL du pilote.

Tout ce dont l'enfant a besoin tient dans le dossier du pipeline. Rejouer un cas ne recompile rien, et se fait sans le reste du banc :

```
psobench --child psobench-out\vagues\job.json
```

La réponse est la ligne de JSON que le parent lit d'habitude. Un pipeline qui a déjà réussi sort en général du cache du pilote à ce second passage, en moins d'une milliseconde.

`reduce` répète ces mêmes étapes à chaque essai, sur une source de plus en plus courte. `import` ne fait que lire et compiler avec `dxc` : il ne touche pas à la carte.

Le code suit ce découpage :

| Fichier | Rôle |
| --- | --- |
| `src/main.rs` | Arguments, commandes `list` et `run`, rapport JSON |
| `src/adapters.rs` | Liste des cartes vues par DXGI, choix de la carte à tester |
| `src/plan.rs` | Du dossier aux pipelines : regroupement des fichiers, compilation, vertex shader ou pixel shader généré, disposition des sommets |
| `src/dxc.rs` | Chargement de `dxcompiler.dll`, compilation, préprocesseur, réflexion |
| `src/rootsig.rs` | Signature racine déduite des ressources que les shaders déclarent |
| `src/job.rs` | Ce que le parent écrit pour l'enfant, et ce que l'enfant répond |
| `src/runner.rs` | Lancement de l'enfant, délai, classement du résultat |
| `src/child.rs` | Le processus enfant : création du pipeline, flux de sous-objets d'un pipeline de maillage, capture d'un plantage |
| `src/report.rs` | Statuts, affichage des lignes, signature d'un résultat |
| `src/reduce.rs` | Commande `reduce` |
| `src/hlsl.rs` | Lecture légère du HLSL pour `import` : points d'entrée, fonctions inutiles |
| `src/import.rs` | Commande `import` |
| `tests/banc.rs` | Tests d'intégration, sur le rendu logiciel |
| `shaders/` | Les shaders d'exemple |

## Compiler

Il faut Rust et `dxcompiler.dll`. La marche à suivre complète est dans « Premier essai ».

```
cargo build --release
```

psobench cherche `dxcompiler.dll` dans le dossier courant et à côté du programme, puis dans leur sous-dossier `tools\dxc\bin\x64`, puis dans le SDK Windows. L'option `--dxc` ou la variable `PSOBENCH_DXC` désignent un autre dossier. La version officielle se trouve dans les publications de `microsoft/DirectXShaderCompiler`.

Avec la chaîne Rust GNU (`x86_64-pc-windows-gnu`), il faut aussi `dlltool` et `as` dans le PATH : ils viennent avec n'importe quel MinGW, celui de Strawberry Perl par exemple. La chaîne MSVC n'a besoin de rien de plus.

## Tester

```
cargo test
```

Les tests unitaires couvrent ce qui ne touche pas à la carte : découverte des shaders, signature racine, classement des résultats, algorithme de réduction, lecture du HLSL pour l'import. Les tests d'intégration lancent le programme entier sur le rendu logiciel de Microsoft, présent sur toute machine Windows : ils passent donc sans carte graphique. L'un d'eux importe un petit projet écrit pour l'occasion, puis passe le résultat au banc. Les pipelines de maillage y sont créés pour de bon quand ce rendu logiciel connaît les mesh shaders ; sur une version trop ancienne, les tests vérifient que le banc le dit et passe au pipeline suivant.

À chaque pull request, GitHub Actions rejoue `cargo fmt --check`, `cargo clippy` et ces tests sur une machine Windows, avec la chaîne MSVC et la version de DXC épinglée dans `.github/workflows/ci.yml`.

## Limites

- Pipelines de calcul, paires vertex/pixel et pipelines de maillage (mesh shader, avec ou sans étape d'amplification). Pas encore de shaders de géométrie, de tessellation ni de pipelines de lancer de rayons (`RayQuery` dans un shader ordinaire fonctionne).
- Le pixel shader généré pour un mesh shader lit ses sorties par sommet, pas ses sorties par primitive : celles-ci ne sont lues que par un vrai `nom.ps.hlsl`.
- Un pipeline créé avec succès n'a pas été exécuté : psobench teste le compilateur du pilote, pas l'image produite.
- Chaque lancement ajoute ses shaders au cache du pilote, sous des noms qui ne resserviront pas. Les pilotes bornent la taille de ce cache et le purgent eux-mêmes.
- L'import reconnaît les points d'entrée d'après le texte, sans compiler chaque fonction à l'essai. Un point d'entrée qu'aucun attribut, aucune sémantique et aucun nom ne désigne lui échappe, et le fichier figure alors dans le bilan comme sans point d'entrée.
- Un fichier importé garde les structures et les variables globales du texte déroulé, même inutiles : il peut rester long. `reduce` sert à ça.
- La réduction travaille par lignes entières : elle ne simplifie pas l'intérieur d'une expression. Elle suppose aussi un défaut qui revient à chaque essai, et le signale à la fin si ce n'est pas le cas.
- Le module fautif d'un plantage n'est connu que si Windows laisse le processus l'écrire : un dépassement de pile ou un arrêt immédiat ne donnent que le code de l'exception.
