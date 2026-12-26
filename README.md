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

## Utilisation

```
psobench list
psobench run shaders
psobench run shaders --adapter "RX 7900" --timeout 30 --validate
psobench reduce shaders\fautif.cs.hlsl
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
| `nom.vs.hlsl` seul | graphique, profondeur seule |

Le point d'entrée est `main`. Une ligne de commentaire en tête de fichier change les réglages d'un shader :

```hlsl
// psobench: entry=CSMain sm=6_5 define=QUALITE=2
```

La signature racine, la disposition des sommets et les formats des cibles de rendu sont déduits des shaders eux-mêmes. Il n'y a rien à déclarer.

## Lire les résultats

| Résultat | Sens |
| --- | --- |
| réussi | Le pipeline a été créé. |
| refusé | Le pilote a rendu une erreur. Avec `--validate`, le détail dit pourquoi. |
| PLANTÉ | Le processus est mort pendant la création. C'est un bug du pilote. |
| BLOQUÉ | Aucune réponse dans le délai. |
| CARTE PERDUE | Le pilote a réinitialisé la carte. |
| non tenté | Le périphérique ou la signature racine n'ont pas pu être créés. |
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

Le résultat va dans `psobench-out\reduit`, avec les autres étapes du pipeline telles quelles : ce dossier se relit avec `psobench run`, et se joint à un rapport de bug. Sur les exemples, un shader de 59 lignes dont le défaut tenait à un appel de fonction est ramené à 15 lignes en 138 essais, dont 24 seulement vont jusqu'à la carte : une source amputée compile rarement, et `dxc` l'écarte avant.

Pour un fichier `.vs.hlsl` ou `.ps.hlsl` qui va par paire, seul le fichier donné est réduit. Une ligne de réglages `// psobench:` n'est jamais retirée.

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

## Compiler

Il faut Rust et `dxcompiler.dll`.

```
cargo build --release
```

psobench cherche `dxcompiler.dll` à côté du programme, dans `tools\dxc\bin\x64`, puis dans le SDK Windows. La version officielle se trouve dans les publications de `microsoft/DirectXShaderCompiler`.

Avec la chaîne Rust GNU (`x86_64-pc-windows-gnu`), il faut aussi `dlltool` et `as` dans le PATH : ils viennent avec n'importe quel MinGW, celui de Strawberry Perl par exemple. La chaîne MSVC n'a besoin de rien de plus.

## Tester

```
cargo test
```

Les tests unitaires couvrent ce qui ne touche pas à la carte : découverte des shaders, signature racine, classement des résultats, algorithme de réduction. Les tests d'intégration lancent le programme entier sur le rendu logiciel de Microsoft, présent sur toute machine Windows : ils passent donc sans carte graphique.

À chaque pull request, GitHub Actions rejoue `cargo fmt --check`, `cargo clippy` et ces tests sur une machine Windows, avec la chaîne MSVC et la version de DXC épinglée dans `.github/workflows/ci.yml`.

## Limites

- Pipelines de calcul et paires vertex/pixel seulement. Pas encore de mesh shaders, de tessellation ni de pipelines de lancer de rayons (`RayQuery` dans un shader ordinaire fonctionne).
- Un pipeline créé avec succès n'a pas été exécuté : psobench teste le compilateur du pilote, pas l'image produite.
- Chaque lancement ajoute ses shaders au cache du pilote, sous des noms qui ne resserviront pas. Les pilotes bornent la taille de ce cache et le purgent eux-mêmes.
- La réduction travaille par lignes entières : elle ne simplifie pas l'intérieur d'une expression. Elle suppose aussi un défaut qui revient à chaque essai, et le signale à la fin si ce n'est pas le cas.
- Le module fautif d'un plantage n'est connu que si Windows laisse le processus l'écrire : un dépassement de pile ou un arrêt immédiat ne donnent que le code de l'exception.
