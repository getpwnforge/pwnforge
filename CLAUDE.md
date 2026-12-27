@AGENTS.md

## Sécurité
- Après toute modification touchant auth, entrées utilisateur, fichiers ou requêtes SQL :
  appliquer les skills `insecure-defaults` et `sharp-edges` avant de conclure.
- Avant un commit : lancer /security-review.
